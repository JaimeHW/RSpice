//! Corners: every specification at every point the run solved.
//!
//! Corners opens with a specification a row and a point a column, as ADE
//! Assembler's Detail view lays a corner run out; the head names each point
//! without a legend: one band row for each coordinate that varies across the
//! run but the last, a run of equal neighbours under one span, and the head
//! row itself stating the last coordinate. Transposed, as the Detail-Transpose
//! view, a point is a row, under section bands, the nominal point first:
//! each point's mark and coordinates lead its row, and every specification is
//! a column to sort by, headed by its name over its limit. What the run gave a
//! specification as a whole is the right panel's, which has one for its
//! subject whatever is selected.
//!
//! Nothing here judges a value. Every cell is the verification sheet's, and
//! its colour is the sheet's status for it: a failure, an error and a value
//! near its limit are marked, a pass is neutral, a point outside the
//! specification's scope reads "n/a", and a point that gave nothing a dash.
//! A run-set sweep, a corner family and a sweep family are all points to the
//! sheet, so all of them fill this view.

use rspice_results::family_projection::FamilyManifest;
use rspice_results::number_format::grouped_count;
use rspice_results::verification::{
    Cell as SheetCell, CellStatus, Evidence, Point, PointAxis, Row, RowStatus, Sheet,
};

use super::toolbar::{PageToolbar, RunChoice, Summary, ToolbarAction, empty_line};
use super::verdict::{Verdict, VerdictCell};
use super::*;
use crate::ui::widgets::table::{
    Cell, Column, ContextRequest, CopiedOnly, DataTable, RowKey, Selection, SortKey, Span,
    TableState, TextRun, fitted_standard_width,
};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::requests::{SetFamilyFilter, ShowSweepOutput};
use crate::workbench::simulate::commands::SimulateCommand;

mod grouped;

pub(super) use grouped::{MARK_COLUMN_W, failure_wash, reading, reading_cell, used_fraction};
use grouped::{limit_runs, points_table};

/// The transposed arrangement's table: a specification a row.
const SPECIFICATIONS_ID: &str = "verify.corners";

/// The transposed arrangement's leading columns: Specification and Limit.
/// Both stay put while the points scroll. The row's worst, least and
/// greatest value are the right panel's.
pub(super) const LEADING: usize = 2;
/// Least width of a point or specification column.
const VALUE_COLUMN_MIN_W: f32 = 88.0;
/// The word the nominal point's head starts with.
const NOMINAL: &str = "Nominal";

/// A coordinate as few digits as it needs, with a true minus sign.
fn coordinate(value: f64) -> String {
    let rounded = (value * 1.0e6).round() / 1.0e6;
    format!("{rounded}").replace('-', "\u{2212}")
}

/// What a point says on one axis, as a head states it: `ss`, `1.62 V`,
/// `125 °C`, `rload = 2k`.
pub(super) fn axis_value(point: &Point, axis: &PointAxis) -> Option<String> {
    match axis {
        PointAxis::Corner => point.corner.clone(),
        PointAxis::Sections => point.sections.clone(),
        PointAxis::File { file } => point.file_sections(file),
        PointAxis::Supply => point
            .supply_voltage
            .map(|volts| format!("{} V", coordinate(volts))),
        PointAxis::Temperature => point
            .temperature_celsius
            .map(|celsius| format!("{} \u{00b0}C", coordinate(celsius))),
        PointAxis::Swept { axis, name } => point
            .swept_values
            .iter()
            .find(|value| value.axis == *axis && value.name == *name)
            .map(|value| format!("{} = {}", value.name, value.value)),
    }
}

/// The number an axis value sorts by, where it has one.
fn axis_number(point: &Point, axis: &PointAxis) -> Option<f64> {
    match axis {
        PointAxis::Supply => point.supply_voltage,
        PointAxis::Temperature => point.temperature_celsius,
        PointAxis::Corner
        | PointAxis::Sections
        | PointAxis::File { .. }
        | PointAxis::Swept { .. } => None,
    }
}

/// An axis as a column head names it.
fn axis_name(axis: &PointAxis) -> String {
    match axis {
        PointAxis::Corner => "Corner".to_owned(),
        PointAxis::Sections => "Model sections".to_owned(),
        PointAxis::File { file } => file.clone(),
        PointAxis::Supply => "Supply".to_owned(),
        PointAxis::Temperature => "Temperature".to_owned(),
        PointAxis::Swept { name, .. } => name.clone(),
    }
}

/// `text` with the nominal mark in front when `point` is the nominal one: the
/// one way the nominal point is told apart, in either arrangement.
fn marked(point: &Point, text: String) -> String {
    match (point.nominal, text.is_empty()) {
        (false, _) => text,
        (true, true) => NOMINAL.to_owned(),
        (true, false) => format!("{NOMINAL} {text}"),
    }
}

/// What a point states on the last axis that varies, or its own name when no
/// axis does: the head row of the transposed arrangement, and the last
/// coordinate of a point's row.
fn last_coordinate(point: &Point, axes: &[PointAxis]) -> String {
    let value = axes
        .last()
        .and_then(|axis| axis_value(point, axis))
        .unwrap_or_else(|| point.label.clone());
    marked(point, value)
}

/// A point as a select or a fact names it: its label, or the nominal mark
/// for a point the run's coordinates do not tell apart.
pub(super) fn point_name(point: &Point) -> String {
    if point.label.is_empty() {
        marked(point, String::new())
    } else {
        marked(point, point.label.clone())
    }
}

/// Every coordinate a point has, nominal or not, for a tooltip and a file.
fn point_detail(point: &Point) -> String {
    if point.nominal {
        format!("{} ({})", point.detail, NOMINAL.to_lowercase())
    } else {
        point.detail.clone()
    }
}

/// The transposed arrangement's head over the point columns: a band row for each
/// varying axis but the last, and the head row's words for each point.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PointHeads {
    pub(super) bands: Vec<Vec<Span>>,
    pub(super) heads: Vec<String>,
}

/// The head that names every point without a legend.
///
/// A band's span runs over equal neighbours, and never across a span of the
/// band above it: two columns that share a supply under two processes are two
/// spans, so every rule in a band row lines up with one in the row above.
pub(super) fn point_heads(sheet: &Sheet) -> PointHeads {
    if sheet.axes.contains(&PointAxis::Corner) {
        return named_heads(sheet);
    }
    let banded = sheet.axes.len().saturating_sub(1);
    let bands = (0..banded)
        .map(|band| {
            let keys = sheet
                .points
                .iter()
                .map(|point| {
                    sheet.axes[..=band]
                        .iter()
                        .map(|axis| axis_value(point, axis).unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join("\u{1f}")
                })
                .collect::<Vec<_>>();
            Span::runs(LEADING, &keys)
                .into_iter()
                .map(|span| {
                    let label = span.label.rsplit('\u{1f}').next().unwrap_or_default();
                    Span::new(label, span.first, span.last)
                })
                .collect()
        })
        .collect();
    PointHeads {
        bands,
        heads: sheet
            .points
            .iter()
            .map(|point| last_coordinate(point, &sheet.axes))
            .collect(),
    }
}

/// The head of a run with named corners, each point named once, as the
/// plot's legend names it: by its corner's name, or the nominal mark, then
/// only by what tells it from the corner's other points; a point no corner
/// names, by every coordinate that varies. A column's words stand at the
/// foot of the head, so a column its name says all of has nothing over it,
/// and a band runs only over the columns that need one, such as a corner
/// swept over temperature.
fn named_heads(sheet: &Sheet) -> PointHeads {
    let name = |point: &Point| {
        point
            .corner
            .clone()
            .or_else(|| point.nominal.then(|| NOMINAL.to_owned()))
    };
    let parts: Vec<Vec<String>> = sheet
        .points
        .iter()
        .map(|point| {
            let own = name(point);
            let tells = |axis: &&PointAxis| {
                own.is_none()
                    || sheet.points.iter().any(|other| {
                        name(other) == own && axis_value(other, axis) != axis_value(point, axis)
                    })
            };
            let parts: Vec<String> = own
                .clone()
                .into_iter()
                .chain(
                    sheet
                        .axes
                        .iter()
                        .filter(|axis| **axis != PointAxis::Corner)
                        .filter(tells)
                        .filter_map(|axis| axis_value(point, axis)),
                )
                .collect();
            if parts.is_empty() {
                vec![point_name(point)]
            } else {
                parts
            }
        })
        .collect();
    let depth = parts.iter().map(Vec::len).max().unwrap_or(1);
    let padded: Vec<Vec<String>> = parts
        .into_iter()
        .map(|parts| {
            let mut padded = vec![String::new(); depth - parts.len()];
            padded.extend(parts);
            padded
        })
        .collect();
    let bands = (0..depth - 1)
        .map(|band| {
            let keys = padded
                .iter()
                .map(|parts| parts[..=band].join("\u{1f}"))
                .collect::<Vec<_>>();
            Span::runs(LEADING, &keys)
                .into_iter()
                .map(|span| {
                    let label = span.label.rsplit('\u{1f}').next().unwrap_or_default();
                    Span::new(label, span.first, span.last)
                })
                .collect()
        })
        .collect();
    PointHeads {
        bands,
        heads: padded
            .into_iter()
            .map(|mut parts| parts.pop().unwrap_or_default())
            .collect(),
    }
}

const fn is_failing(status: CellStatus) -> bool {
    matches!(status, CellStatus::Fail | CellStatus::Error)
}

/// Whether `row` fails, or could not be judged, at the point `cell` is of: a
/// waived specification fails nowhere.
fn fails(row: &Row, cell: &SheetCell) -> bool {
    judged_status(row, cell).is_some_and(is_failing)
}

/// The specifications the transposed arrangement lists, by their place in
/// the sheet: every one, or only those with a failing cell.
pub(super) fn shown_specifications(sheet: &Sheet, failing_only: bool) -> Vec<usize> {
    (0..sheet.rows.len())
        .filter(|row| {
            !failing_only
                || sheet.rows[*row]
                    .cells
                    .iter()
                    .any(|cell| fails(&sheet.rows[*row], cell))
        })
        .collect()
}

/// The points Corners lists as it opens: every one, or only those where some
/// specification fails.
pub(super) fn shown_points(sheet: &Sheet, failing_only: bool) -> Vec<usize> {
    (0..sheet.points.len())
        .filter(|point| {
            !failing_only
                || sheet
                    .rows
                    .iter()
                    .any(|row| row.cells.get(*point).is_some_and(|cell| fails(row, cell)))
        })
        .collect()
}

/// How many of the run's points some specification fails at.
pub(crate) fn failing_points(sheet: &Sheet) -> usize {
    shown_points(sheet, true).len()
}

/// How bad a cell's status is, worst highest; `None` for a cell that judged
/// nothing.
const fn severity(status: CellStatus) -> Option<u8> {
    match status {
        CellStatus::Pass => Some(0),
        CellStatus::Near => Some(1),
        CellStatus::NotRun => Some(2),
        CellStatus::Fail => Some(3),
        CellStatus::Error => Some(4),
        CellStatus::Excluded | CellStatus::Absent => None,
    }
}

/// What `cell` says of its point, as the status bar's count would: its
/// status where its row has a limit the run answers and no waiver settles
/// it, and a failed measurement wherever the count counts one; `None` for a
/// value a specification only tracks, which judges nothing.
fn judged_status(row: &Row, cell: &SheetCell) -> Option<CellStatus> {
    let counted = matches!(
        row.status,
        Some(
            RowStatus::Pass
                | RowStatus::Near
                | RowStatus::Fail
                | RowStatus::Error
                | RowStatus::NotMeasured
        )
    );
    let limited = !matches!(
        row.comparison,
        rspice_results::specification::SpecificationComparison::Tracked
    );
    (counted && (limited || cell.status == CellStatus::Error) && severity(cell.status).is_some())
        .then_some(cell.status)
}

/// A point's status: the worst of its judged cells; `None`, a blank
/// Status, for a point none of whose specifications has a limit.
pub(super) fn point_status(sheet: &Sheet, point: usize) -> Option<CellStatus> {
    sheet
        .rows
        .iter()
        .filter_map(|row| judged_status(row, row.cells.get(point)?))
        .max_by_key(|status| severity(*status))
}

/// A limit as its row states it: `≥ 40 dB`, `≤ 1.2 mA`, `10 dB … 20 dB`.
pub(crate) fn limit_text(row: &Row) -> String {
    rspice_results::verification::limit_text(&row.comparison, &row.unit).unwrap_or_default()
}

/// What a tracked specification's empty limit says on hover.
const TRACKED_HINT: &str = "Tracked: recorded, not judged.";

/// What a limit says on hover: that it is tightened by its guard band where
/// it has one, or that there is none to judge by.
fn limit_hint(row: &Row) -> Option<String> {
    if limit_text(row).is_empty() {
        Some(TRACKED_HINT.to_owned())
    } else {
        (row.guard_band > 0.0).then(|| {
            format!(
                "Judged against the limit tightened by its guard band of {}.",
                format_bound(row.guard_band, &row.unit)
            )
        })
    }
}

/// A limit's cell: its words in mono, nothing for a specification that only
/// tracks its value, and on hover what [`limit_hint`] says of it.
fn limit_cell(row: &Row) -> Cell {
    with_guard_band(row, Cell::number(limit_text(row)))
}

/// A limit's cell where its numbers stand out from its words and its unit;
/// on hover what [`limit_hint`] says of it.
pub(super) fn limit_runs_cell(row: &Row) -> Cell {
    with_guard_band(row, Cell::runs(limit_runs(&limit_text(row))))
}

/// `cell`, a limit's, saying on hover what [`limit_hint`] says of it.
fn with_guard_band(row: &Row, cell: Cell) -> Cell {
    match limit_hint(row) {
        Some(hint) => cell.hint(hint),
        None => cell,
    }
}

/// What follows a limit in a sentence: the guard band it is tightened by,
/// nothing where it has none.
pub(super) fn guarded_words(row: &Row) -> String {
    if row.guard_band > 0.0 {
        format!(" guarded by {}", format_bound(row.guard_band, &row.unit))
    } else {
        String::new()
    }
}

/// What a limit's margin is a share of: a one-sided limit's bound, half the
/// range its guard band leaves; `None` for a specification that only tracks
/// its value.
fn limit_scale(row: &Row) -> Option<f64> {
    match row.comparison.bounds() {
        (Some(bound), None) | (None, Some(bound)) => Some(bound.abs()),
        (Some(min), Some(max)) => Some((max - min) * 0.5 - row.guard_band),
        (None, None) => None,
    }
}

/// A value as its hover and the inspector state it: in full, then how far
/// inside or over its limit it is, inside as a share of the limit too, and
/// near its limit where it is: `872.3 µA: 4.128 mA inside ≤ 5 mA (83 %)`,
/// `8.723 mA: 3.723 mA over ≤ 5 mA`. A value a specification only tracks
/// is stated alone; `None` for a cell with no value.
pub(super) fn reading_words(row: &Row, cell: &SheetCell) -> Option<String> {
    let value = cell.value?;
    let shown = format_value(value, &row.unit);
    let limit = limit_text(row);
    let Some(margin) = cell.signed_margin.filter(|_| !limit.is_empty()) else {
        return Some(shown);
    };
    let apart = difference_text(margin.abs(), value, &row.unit);
    let apart = apart.trim_start_matches(['+', '\u{2212}']);
    let guarded = guarded_words(row);
    if margin.is_sign_negative() {
        return Some(format!("{shown}: {apart} over {limit}{guarded}"));
    }
    let share = limit_scale(row)
        .filter(|scale| *scale > 0.0)
        .map(|scale| {
            let percent = margin / scale * 100.0;
            if percent < 10.0 {
                format!(" ({percent:.1} %)")
            } else {
                format!(" ({percent:.0} %)")
            }
        })
        .unwrap_or_default();
    let near = if cell.status == CellStatus::Near {
        ", near its limit"
    } else {
        ""
    };
    Some(format!(
        "{shown}: {apart} inside {limit}{guarded}{share}{near}"
    ))
}

/// What settles a waived row's failures, as its hover says it; `None` for a
/// row no waiver settles.
pub(super) fn waiver_words(row: &Row) -> Option<String> {
    (row.status == Some(RowStatus::Waived)).then(|| {
        row.waiver.as_ref().map_or_else(
            || "Waived".to_owned(),
            |waiver| format!("Waived under {}", waiver.reference),
        )
    })
}

/// One sheet cell as the table shows it, inked by its status and nothing
/// else, its value, limit and margin on hover.
pub(super) fn value_cell(row: &Row, cell: &SheetCell) -> Cell {
    let unit = row.unit.as_str();
    let number =
        |value: f64| Cell::number(format_value(value, unit)).sort_by(SortKey::Number(value));
    let margin = |shown: Cell| match reading_words(row, cell) {
        Some(words) => shown.hint(words),
        None => shown,
    };
    if let Some(waiver) = waiver_words(row)
        && is_failing(cell.status)
    {
        let shown = match cell.value {
            Some(value) => number(value),
            None => Cell::text(status_word(cell.status)).sort_by(SortKey::Missing),
        };
        let found = cell.failure.clone().or_else(|| reading_words(row, cell));
        return shown.hint(found.map_or_else(
            || waiver.clone(),
            |found| format!("{}. {waiver}", found.trim_end_matches('.')),
        ));
    }
    match (cell.status, cell.value) {
        (CellStatus::Pass, Some(value)) => margin(number(value)),
        (CellStatus::Near, Some(value)) => margin(number(value).judged(Verdict::Near)),
        (CellStatus::Fail, Some(value)) => margin(number(value).judged(Verdict::Fail)),
        (CellStatus::Fail, None) => Cell::verdict(Verdict::Fail),
        (CellStatus::Error, value) => Cell::problem(
            value.map_or_else(|| "Error".to_owned(), |value| format_value(value, unit)),
            Problem::Failure,
        )
        .hint(
            cell.failure
                .as_deref()
                .unwrap_or("The simulation or the measurement failed at this point."),
        )
        .sort_by(SortKey::Missing),
        (CellStatus::NotRun, Some(value)) => {
            number(value).hint("Not all of the trials at this point have run.")
        }
        (CellStatus::NotRun, None) => {
            let mut cell = Cell::absent().hint("The run has not solved this point.");
            cell.text = "not run".to_owned();
            cell
        }
        (CellStatus::Excluded, _) => {
            let mut cell = Cell::absent().hint("Outside this specification's scope.");
            cell.text = "n/a".to_owned();
            cell
        }
        (CellStatus::Pass | CellStatus::Near | CellStatus::Absent, _) => Cell::absent(),
    }
}

/// The least and greatest value a row's points gave.
fn extremes(row: &Row) -> Option<(f64, f64)> {
    row.cells
        .iter()
        .filter_map(|cell| cell.value)
        .filter(|value| value.is_finite())
        .fold(None, |held, value| match held {
            None => Some((value, value)),
            Some((low, high)) => Some((low.min(value), high.max(value))),
        })
}

/// The toolbar's one line: how many points, and what fails where.
pub(super) fn corners_summary(sheet: &Sheet) -> Summary {
    let words = corners_line(sheet);
    if sheet.summary.counts.fail + sheet.summary.counts.error > 0 {
        Summary::failing(words)
    } else {
        Summary::plain(words)
    }
}

/// Corners in words: how many points, then how many specifications fail and
/// where, or are near a limit or pass, and how many were not measured or are
/// waived. The counts are those of Specifications.
pub(crate) fn corners_line(sheet: &Sheet) -> String {
    let counts = sheet.summary.counts;
    let mut parts = vec![sheet.points_words()];
    let failing = counts.fail + counts.error;
    if failing > 0 {
        let verb = if failing == 1 { "fails" } else { "fail" };
        parts.push(match shown_points(sheet, true).as_slice() {
            // A yield under its limit is of no one point.
            [] => format!("{failing} {verb}"),
            [point] => format!("{failing} {verb} at {}", point_name(&sheet.points[*point])),
            several => format!(
                "{failing} {verb} at {} points",
                grouped_count(several.len())
            ),
        });
    } else if counts.near > 0 {
        parts.push(format!("{} near the limit", counts.near));
    } else if counts.pass > 0 {
        parts.push(if counts.pass == 1 {
            "1 specification passes".to_owned()
        } else {
            format!("{} specifications pass", counts.pass)
        });
    }
    parts.extend(sheet.unmeasured_words());
    if counts.waived > 0 {
        parts.push(format!("{} waived", counts.waived));
    }
    parts.join(" \u{00b7} ")
}

/// The axes the points arrangement heads a column with: every varying
/// axis, and Corner first wherever a point has a corner's name or is the
/// nominal point, so the nominal mark stands in a column of names and the
/// coordinate columns hold values only.
pub(super) fn point_axes(sheet: &Sheet) -> Vec<PointAxis> {
    let mut axes = sheet.axes.clone();
    if !axes.is_empty()
        && !axes.contains(&PointAxis::Corner)
        && sheet.points.iter().any(|point| point.nominal)
    {
        axes.insert(0, PointAxis::Corner);
    }
    axes
}

/// The points arrangement's leading columns: the point's mark, then one
/// per axis it heads, or the point's name when nothing varies.
pub(super) fn point_leading(sheet: &Sheet) -> usize {
    point_axes(sheet).len().max(1) + 1
}

/// What a point holds on one axis, as its row's cell under that
/// axis's head: the value alone, its unit muted where the axis has one
/// (`125 °C`, `1.62 V`, `1k`); under Corner, the corner's name or the
/// nominal mark.
pub(super) fn coordinate_cell(point: &Point, axis: &PointAxis) -> Cell {
    let reading = |value: f64, unit: &str| {
        Cell::runs(vec![
            TextRun::Value(coordinate(value)),
            TextRun::Muted(format!(" {unit}")),
        ])
    };
    let cell = match axis {
        PointAxis::Corner => match (&point.corner, point.nominal) {
            (Some(name), _) => Cell::text(name),
            (None, true) => Cell::text(NOMINAL),
            (None, false) => Cell::empty(),
        },
        PointAxis::Sections => point
            .sections
            .as_deref()
            .map_or_else(Cell::empty, Cell::text),
        PointAxis::File { file } => point
            .file_sections(file)
            .map_or_else(Cell::empty, |sections| Cell::text(&sections)),
        PointAxis::Supply => point
            .supply_voltage
            .map_or_else(Cell::empty, |volts| reading(volts, "V")),
        PointAxis::Temperature => point
            .temperature_celsius
            .map_or_else(Cell::empty, |celsius| reading(celsius, "\u{00b0}C")),
        PointAxis::Swept { axis, name } => point
            .swept_values
            .iter()
            .find(|value| value.axis == *axis && value.name == *name)
            .map_or_else(Cell::empty, |value| {
                Cell::runs(vec![TextRun::Value(value.value.clone())])
            }),
    };
    match axis_number(point, axis) {
        Some(value) => cell.sort_by(SortKey::Number(value)),
        None => cell,
    }
}

/// The cell the reader selected in Corners: its point, and its
/// specification when the selection names one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SelectedPoint {
    pub(crate) point: usize,
    pub(crate) row: Option<usize>,
}

/// The cell Corners' selection names, read through either arrangement.
///
/// Rows are keyed by their place in the sheet, a point's as Corners opens
/// and a specification's transposed, so the selection is the same cell
/// however the rows are sorted or filtered.
pub(crate) fn selected_point(
    sheet: &Sheet,
    session: &VerificationSessionState,
) -> Option<SelectedPoint> {
    if sheet.points.len() < 2 {
        return None;
    }
    let selection = session.corners_table.selection.as_ref()?;
    let Some(RowKey::Number(key)) = selection.key else {
        return None;
    };
    let key = usize::try_from(key).ok()?;
    if session.corners_by_point {
        let row = selection
            .column
            .and_then(|column| column.checked_sub(point_leading(sheet)))
            .filter(|row| *row < sheet.rows.len());
        (key < sheet.points.len()).then_some(SelectedPoint { point: key, row })
    } else {
        let point = selection.column?.checked_sub(LEADING)?;
        (key < sheet.rows.len() && point < sheet.points.len()).then_some(SelectedPoint {
            point,
            row: Some(key),
        })
    }
}

/// The specification whose row the reader selected by its name or its limit,
/// so at no point: a row of the transposed arrangement.
fn selected_specification(sheet: &Sheet, session: &VerificationSessionState) -> Option<usize> {
    let selection = session.corners_table.selection.as_ref()?;
    let Some(RowKey::Number(key)) = selection.key else {
        return None;
    };
    let row = usize::try_from(key).ok()?;
    (!session.corners_by_point && row < sheet.rows.len()).then_some(row)
}

/// The same cell selected in the other arrangement, once the reader turns the
/// table: a point with no specification has no cell in the transposed one.
pub(super) fn turned_selection(
    sheet: &Sheet,
    selected: SelectedPoint,
    transposed: bool,
) -> Option<Selection> {
    if !transposed {
        Some(Selection {
            row: selected.point,
            key: Some(RowKey::Number(selected.point as u64)),
            column: selected.row.map(|row| point_leading(sheet) + row),
        })
    } else {
        let row = selected.row?;
        Some(Selection {
            row,
            key: Some(RowKey::Number(row as u64)),
            column: Some(LEADING + selected.point),
        })
    }
}

/// Arrange Corners `transposed`, a specification a row as it opens, or a
/// point a row, the selected cell carried across;
/// the sort and the sideways scroll belong to the arrangement left.
fn arrange(cx: &mut Cx<'_, SimulateFeature>, transposed: bool) {
    let turned = cx.model.simulation.verification_sheet().and_then(|sheet| {
        let selected = selected_point(sheet, &cx.state.verification)?;
        turned_selection(sheet, selected, transposed)
    });
    let session = &mut cx.state.verification;
    session.corners_by_point = !transposed;
    session.corners_table.selection = turned;
    session.corners_table.sort = None;
    session.corners_table.scroll_x = 0.0;
}

/// Corners opens with a point a row on a phone-width window even where the
/// reader left it transposed, so a sweep's many points scroll down the
/// screen and its few specifications across it.
pub(super) fn open_by_point(cx: &mut Cx<'_, SimulateFeature>) {
    if !cx.state.verification.corners_by_point {
        arrange(cx, false);
    }
}

/// Open the analysis of the run Verify reads that `evidence` names in
/// Results, narrowed to the member of its family it names where the family
/// view can be.
pub(super) fn open_in_results(cx: &mut Cx<'_, SimulateFeature>, evidence: Evidence) {
    if !cx.model.simulation.select_analysis(evidence.analysis) {
        record_action(
            &mut cx.state.verification,
            Err("Nothing was opened: the analysis is no longer in this run.".to_owned()),
        );
        return;
    }
    record_action(&mut cx.state.verification, Ok(()));
    let filter = evidence
        .sample
        .map(|sample| format!("sample = {}", sample + 1))
        .filter(|filter| {
            cx.model
                .simulation
                .active_analysis()
                .and_then(|analysis| {
                    FamilyManifest::from_metadata(
                        analysis.analysis_type,
                        analysis.family_metadata.as_ref(),
                    )
                    .ok()?
                })
                .is_some_and(|family| {
                    family
                        .matching_source_indices(filter)
                        .is_ok_and(|members| !members.is_empty())
                })
        });
    cx.wb.activate(crate::workbench::state::Workspace::Results);
    if let Some(filter) = filter {
        // The family form seeds its filter when its command opens it, so the
        // member is narrowed to once that command has run.
        cx.wb.outbox.push(SetFamilyFilter(filter));
        cx.execute(ids::FAMILY_SLICING);
    }
}

/// The name Results' sweep viewer draws `row`'s measurement under across
/// the points of the analysis behind `evidence`; `None` where the analysis
/// has no other points to plot across, or the viewer does not hold that
/// measurement and could only draw another.
fn sweep_output(
    run: &crate::state::SimulationRun,
    row: &Row,
    evidence: Evidence,
) -> Option<String> {
    use rspice_results::sweep_table::{OutputKind, has_sweep_table, sweep_table};
    if !has_sweep_table(&run.analyses, evidence.analysis) {
        return None;
    }
    sweep_table(&run.analyses, evidence.analysis)?
        .output(&row.measurement)
        .filter(|output| output.kind != OutputKind::Signal)
        .map(|output| output.name.clone())
}

/// Plot one measurement of the run Verify reads in Results across every
/// point, in Results' sweep viewer over the analysis behind `evidence`, as
/// ADE plots across corners: `output` is the measurement, by the name the
/// viewer draws it under.
fn plot_across_corners(cx: &mut Cx<'_, SimulateFeature>, evidence: Evidence, output: String) {
    if !cx.model.simulation.select_analysis(evidence.analysis) {
        record_action(
            &mut cx.state.verification,
            Err("Nothing was plotted: the analysis is no longer in this run.".to_owned()),
        );
        return;
    }
    record_action(&mut cx.state.verification, Ok(()));
    cx.wb.activate(crate::workbench::state::Workspace::Results);
    cx.execute(ids::RESULT_SWEEP);
    // The viewer opens on the measurement once its command has run.
    cx.wb.outbox.push(ShowSweepOutput(output));
}

/// One section of what the inspector states about a selection.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FactSection {
    pub(crate) title: String,
    pub(crate) rows: Vec<(String, String)>,
}

/// A cell's status as a word.
pub(crate) const fn status_word(status: CellStatus) -> &'static str {
    match status {
        CellStatus::Pass => "Pass",
        CellStatus::Near => "Near the limit",
        CellStatus::Fail => "Fail",
        CellStatus::Error => "Failed to give a value",
        CellStatus::NotRun => "Not run",
        CellStatus::Excluded => "Outside its scope",
        CellStatus::Absent => "No value",
    }
}

/// What the inspector states of what is selected in Corners: the
/// specification's answer across the run, then what the selected point is and
/// what it gave. With nothing selected, the first failing specification's
/// answer, else the first's.
pub(crate) fn corners_facts(model: &Model, session: &VerificationSessionState) -> Vec<FactSection> {
    let Some(sheet) = model.simulation.verification_sheet() else {
        return Vec::new();
    };
    let selected = selected_point(sheet, session);
    let specification = match selected {
        Some(selected) => selected.row,
        None => selected_specification(sheet, session).or_else(|| {
            sheet
                .rows
                .iter()
                .position(|row| matches!(row.status, Some(RowStatus::Fail | RowStatus::Error)))
                .or_else(|| (!sheet.rows.is_empty()).then_some(0))
        }),
    };
    let mut sections = Vec::new();
    if let Some(row) = specification.and_then(|row| sheet.rows.get(row)) {
        sections.push(specification_facts(sheet, row));
    }
    if let Some(selected) = selected {
        sections.extend(point_facts(model, sheet, selected));
    }
    sections
}

/// The point `selected` names: what it gave its specification and where that
/// came from, then its conditions; a point no specification of which is
/// selected, its conditions, then what it gave every one.
fn point_facts(model: &Model, sheet: &Sheet, selected: SelectedPoint) -> Vec<FactSection> {
    let point = &sheet.points[selected.point];
    // Each file the point read sections from, where its record says which.
    let mut axes = point
        .sections_by_file
        .files()
        .iter()
        .map(|held| PointAxis::File {
            file: held.file.clone(),
        })
        .collect::<Vec<_>>();
    if axes.is_empty() {
        axes.push(PointAxis::Sections);
    }
    axes.extend([PointAxis::Supply, PointAxis::Temperature]);
    let mut conditions = axes
        .iter()
        .filter_map(|axis| Some((axis_name(axis), axis_value(point, axis)?)))
        .collect::<Vec<_>>();
    conditions.extend(
        point
            .swept_values
            .iter()
            .map(|value| (value.name.clone(), value.value.clone())),
    );
    conditions.push((
        NOMINAL.to_owned(),
        if point.nominal { "Yes" } else { "No" }.to_owned(),
    ));
    let title = point_name(point);
    let Some(row) = selected.row.and_then(|row| sheet.rows.get(row)) else {
        let mut sections = vec![FactSection {
            title,
            rows: conditions,
        }];
        if !sheet.rows.is_empty() {
            // The whole point: what it gave every specification, against the
            // limit and by the margin.
            sections.push(FactSection {
                title: "Values".to_owned(),
                rows: sheet
                    .rows
                    .iter()
                    .map(|row| {
                        let cell = &row.cells[selected.point];
                        let value = reading_words(row, cell)
                            .unwrap_or_else(|| status_word(cell.status).to_owned());
                        (row.name.clone(), value)
                    })
                    .collect(),
            });
        }
        return sections;
    };
    let cell = &row.cells[selected.point];
    let mut rows = vec![(
        "Value".to_owned(),
        cell.value.map_or_else(
            || status_word(cell.status).to_owned(),
            |value| format_value(value, &row.unit),
        ),
    )];
    if let Some((value, margin)) = cell.value.zip(cell.signed_margin) {
        rows.push((
            "Margin".to_owned(),
            difference_text(margin, value, &row.unit),
        ));
    }
    if let Some(status) = judged_status(row, cell) {
        rows.push(("Status".to_owned(), status_word(status).to_owned()));
    }
    if let Some((analysis, evidence)) = cell.evidence.and_then(|evidence| {
        let run = model.simulation.active_run()?;
        Some((run.analyses.get(evidence.analysis)?, evidence))
    }) {
        rows.push(("Analysis".to_owned(), analysis.label.clone()));
        // Of many trials at the point, the one whose value stands there.
        let trial = analysis.trial().map(|trial| trial.member()).or_else(|| {
            let family = analysis.family_metadata.as_ref()?;
            let member = &family.member_measurements().get(evidence.sample?)?.member;
            Some(member.clone())
        });
        if let Some(number) = trial.and_then(|member| member.trial_number()) {
            rows.push(("Trial".to_owned(), number.to_string()));
        }
    }
    rows.extend(conditions);
    vec![FactSection { title, rows }]
}

/// What the run gave one specification: its worst value and where it fell,
/// its least and its greatest, its limit, and how many of the points it
/// judged pass.
fn specification_facts(sheet: &Sheet, row: &Row) -> FactSection {
    let mut rows = Vec::new();
    let mut state = |label: &str, value: String| rows.push((label.to_owned(), value));
    if let Some(value) = row.worst.as_ref().and_then(|worst| worst.value) {
        state("Worst", format_value(value, &row.unit));
        if let Some(point) = row.worst.as_ref().and_then(|worst| worst.point)
            && let Some(point) = sheet.points.get(point)
        {
            state("Worst at", point_name(point));
        }
    }
    if let Some((low, high)) = extremes(row) {
        state("Min", format_value(low, &row.unit));
        state("Max", format_value(high, &row.unit));
    }
    let limit = limit_text(row);
    if !limit.is_empty() {
        state("Limit", limit);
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
        state(
            "Passing",
            format!(
                "{} of {}",
                grouped_count(passing),
                grouped_count(judged.len())
            ),
        );
    }
    FactSection {
        title: row.name.clone(),
        rows,
    }
}

/// The sheet as Corners shows it, as comma-separated values: values in the
/// specification's unit at full precision, `n/a` outside a specification's
/// scope, `error` where its measurement failed, nothing where a point gave
/// nothing. A point is named by every coordinate it has.
pub(super) fn corners_csv(sheet: &Sheet, transposed: bool, failing_only: bool) -> String {
    use rspice_formats::table::escape_csv_field as field;
    let value = |cell: &SheetCell| match (cell.status, cell.value) {
        (CellStatus::Error, _) => "error".to_owned(),
        (CellStatus::Excluded, _) => "n/a".to_owned(),
        (_, Some(value)) => format!("{value}"),
        (_, None) => String::new(),
    };
    let line = |fields: Vec<String>| {
        fields
            .iter()
            .map(|text| field(text))
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut lines = Vec::new();
    if !transposed {
        let mut head = vec!["Point".to_owned()];
        head.extend(sheet.axes.iter().map(axis_name));
        head.push("Status".to_owned());
        head.extend(sheet.rows.iter().map(|row| {
            if row.unit.is_empty() {
                row.name.clone()
            } else {
                format!("{} ({})", row.name, row.unit)
            }
        }));
        lines.push(line(head));
        for point in shown_points(sheet, failing_only) {
            let at = &sheet.points[point];
            let mut fields = vec![point_detail(at)];
            fields.extend(
                sheet
                    .axes
                    .iter()
                    .map(|axis| axis_value(at, axis).unwrap_or_default()),
            );
            fields.push(
                point_status(sheet, point)
                    .map_or("", status_word)
                    .to_owned(),
            );
            fields.extend(sheet.rows.iter().map(|row| value(&row.cells[point])));
            lines.push(line(fields));
        }
    } else {
        let mut head = ["Specification", "Unit", "Limit", "Min", "Max"]
            .map(str::to_owned)
            .to_vec();
        head.extend(sheet.points.iter().map(point_detail));
        lines.push(line(head));
        for row in shown_specifications(sheet, failing_only) {
            let row = &sheet.rows[row];
            let (low, high) = extremes(row)
                .map_or((String::new(), String::new()), |(low, high)| {
                    (format!("{low}"), format!("{high}"))
                });
            let mut fields = vec![
                row.name.clone(),
                row.unit.clone(),
                limit_text(row),
                low,
                high,
            ];
            fields.extend(row.cells.iter().map(value));
            lines.push(line(fields));
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

/// Write the sheet as Corners shows it to a file the reader picks.
fn export_corners(cx: &mut Cx<'_, SimulateFeature>, csv: &str) {
    export_csv(cx, ("Export Corners", "corners.csv", "corners"), csv);
}

/// Write `csv` to a file the reader picks: the dialog's title, the file's
/// default name, and what was exported, as a refusal names it.
pub(super) fn export_csv(
    cx: &mut Cx<'_, SimulateFeature>,
    (title, default_name, what): (&str, &str, &str),
    csv: &str,
) {
    use crate::workbench::workflows::export_workflow::SaveDialogConfig;

    let result: Result<(), String> = (|| {
        let Some(path) = cx.handles.export_io.show_save_dialog(SaveDialogConfig {
            title,
            default_name,
            filter_name: "Comma-separated values",
            filter_extensions: &["csv"],
        })?
        else {
            return Ok(());
        };
        let destination = cx.handles.export_io.observe_destination(&path)?;
        cx.handles
            .export_io
            .write_text_file_observed(&destination, csv)
    })();
    record_action(
        &mut cx.state.verification,
        result.map_err(|error| format!("The {what} were not exported: {error}")),
    );
}

/// What the Corners toolbar can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CornerAction {
    Transpose,
    FailingOnly,
    Export,
}

const CORNER_ACTIONS: [CornerAction; 3] = [
    CornerAction::Transpose,
    CornerAction::FailingOnly,
    CornerAction::Export,
];

/// What the reader can ask of a cell: by its row menu, or by a double-click
/// or Enter, which open it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellAction {
    /// Open the analysis that gave the value in Results.
    Open,
    /// Plot that analysis in Results across every point.
    Plot,
    /// Copy the selected row under its heads.
    Copy,
}

/// What the reader asked of the table this frame.
#[derive(Debug, Clone, Copy, Default)]
struct Asked {
    /// What was asked of a cell, as a specification and a point of the
    /// sheet; a copy is answered by the table itself.
    act: Option<(CellAction, usize, usize)>,
}

/// The specification a point's mark speaks for: the worst it judged, the
/// first of equals, else the first.
fn worst_specification(sheet: &Sheet, point: usize) -> Option<usize> {
    sheet
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let status = judged_status(row, row.cells.get(point)?)?;
            Some((index, severity(status)?))
        })
        .max_by_key(|(index, severity)| (*severity, std::cmp::Reverse(*index)))
        .map(|(index, _)| index)
        .or_else(|| (!sheet.rows.is_empty()).then_some(0))
}

/// Where a row menu's Copy leaves its ask for the table's next frame.
fn copy_id(table: &str) -> egui::Id {
    egui::Id::new((table, "copy asked"))
}

/// Ask `table` to copy its selection: a row menu's choice is known only
/// once the table is drawn, so the table copies the frame after.
fn ask_copy(ui: &Ui, table: &str) {
    ui.ctx()
        .data_mut(|data| data.insert_temp(copy_id(table), true));
    ui.ctx().request_repaint();
}

/// Whether a row menu asked `table` to copy its selection, answered once.
fn copy_asked(ui: &Ui, table: &str) -> bool {
    ui.ctx()
        .data_mut(|data| data.remove_temp::<bool>(copy_id(table)))
        .unwrap_or(false)
}

/// The row menu of a Corners table: Open in Results for the cell `cell_at`
/// names by its row, as a specification and a point of the sheet, and Plot
/// across corners where the analysis behind it has other points to plot the
/// specification's measurement across; Copy for any row, which the table
/// answers the frame after.
/// Returns the cell action taken.
fn cell_menu(
    ui: &Ui,
    table: &str,
    request: Option<ContextRequest>,
    (run, sheet): (Option<&crate::state::SimulationRun>, &Sheet),
    cell_at: impl Fn(usize) -> Option<(usize, usize)>,
) -> Option<(CellAction, usize, usize)> {
    let items = |row: usize| {
        let cell = cell_at(row);
        let row = cell.and_then(|(spec, _)| sheet.rows.get(spec));
        let evidence = cell
            .zip(row)
            .and_then(|((_, point), row)| row.cells.get(point)?.evidence);
        let plots = run
            .zip(row)
            .zip(evidence)
            .is_some_and(|((run, row), evidence)| sweep_output(run, row, evidence).is_some());
        let mut items = Vec::new();
        if evidence.is_some() {
            items.push(("Open in Results", CellAction::Open));
        }
        if plots {
            items.push(("Plot across corners", CellAction::Plot));
        }
        items.push(("Copy", CellAction::Copy));
        items
    };
    let (row, choice) = super::checks::row_menu(ui, table, request, items)?;
    match items(row).get(choice)?.1 {
        CellAction::Copy => {
            ask_copy(ui, table);
            None
        }
        action => cell_at(row).map(|(spec, point)| (action, spec, point)),
    }
}

pub(super) fn corners(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let session = &cx.state.verification;
    let (transposed, failing_only) = (!session.corners_by_point, session.corners_failing_only);
    let sheet = cx.model.simulation.verification_sheet();
    let points = sheet.map_or(0, |sheet| sheet.points.len());
    let has_rows = sheet.is_some_and(|sheet| points > 1 && !sheet.rows.is_empty());
    let actions = if has_rows {
        vec![
            ToolbarAction::new("Transpose").toggled(!transposed),
            ToolbarAction::new("Failing only").toggled(failing_only),
            ToolbarAction::new("Export CSV"),
        ]
    } else {
        Vec::new()
    };
    let summary = sheet.filter(|_| points > 1).map(|sheet| {
        let summary = if sheet.rows.is_empty() {
            Summary::plain(sheet.points_words())
        } else {
            corners_summary(sheet)
        };
        summary.of_run(cx.model.changed_since_shown_run())
    });
    let output = PageToolbar {
        title: VerificationPage::Corners.label(),
        tests: TestChoice::of(cx.model),
        runs: &RunChoice::default(),
        summary,
        actions: &actions,
        views: None,
    }
    .show(ui);
    let action = output
        .action
        .and_then(|index| CORNER_ACTIONS.get(index))
        .copied();
    match action {
        Some(CornerAction::Transpose) => arrange(cx, !transposed),
        Some(CornerAction::FailingOnly) => {
            cx.state.verification.corners_failing_only = !failing_only;
        }
        Some(CornerAction::Export) => {
            if let Some(csv) = sheet.map(|sheet| corners_csv(sheet, transposed, failing_only)) {
                export_corners(cx, &csv);
            }
        }
        None => {}
    }
    action_problem_line(ui, cx.model, cx.state);
    // The table is drawn as the reader just left it arranged, so a turned
    // selection meets the rows it names.
    let session = &cx.state.verification;
    let (transposed, failing_only) = (!session.corners_by_point, session.corners_failing_only);

    let Some(sheet) = cx
        .model
        .simulation
        .verification_sheet()
        .filter(|sheet| sheet.points.len() > 1)
    else {
        let text = if points == 1 {
            "This run solved one point. Add rows on Corners & sweeps to verify across corners."
        } else {
            "No run to verify across corners. Add rows on Corners & sweeps, then run the test."
        };
        if empty_line(ui, text, Some("Open Corners & sweeps")) {
            cx.execute(SimulateCommand::Page(crate::state::SimulationPage::RunSet).key());
        }
        return;
    };
    if sheet.rows.is_empty() {
        let text = format!(
            "No specification to verify across these {} points.",
            grouped_count(points)
        );
        if empty_line(ui, &text, Some("Open specifications")) {
            cx.execute(SimulateCommand::Verify(VerificationPage::Specifications).key());
        }
        return;
    }
    let shown = if transposed {
        shown_specifications(sheet, failing_only)
    } else {
        shown_points(sheet, failing_only)
    };
    if shown.is_empty() {
        let _ = empty_line(
            ui,
            &format!(
                "Nothing fails across these {} points.",
                grouped_count(points)
            ),
            None,
        );
        return;
    }
    let run = cx.model.simulation.active_run();
    let state = &mut cx.state.verification.corners_table;
    let asked = if transposed {
        specifications_table(ui, (run, sheet), &shown, state)
    } else {
        points_table(ui, (run, sheet), &shown, state)
    };
    let asked = asked.act.and_then(|(action, row, point)| {
        let run = cx.model.simulation.active_run()?;
        let sheet = cx.model.simulation.verification_sheet()?;
        let row = sheet.rows.get(row)?;
        let evidence = row.cells.get(point)?.evidence?;
        let output = (action == CellAction::Plot)
            .then(|| sweep_output(run, row, evidence))
            .flatten();
        Some((action, evidence, output))
    });
    match asked {
        Some((CellAction::Open, evidence, _)) => open_in_results(cx, evidence),
        Some((CellAction::Plot, evidence, Some(output))) => {
            plot_across_corners(cx, evidence, output);
        }
        Some((CellAction::Plot, _, None) | (CellAction::Copy, ..)) | None => {}
    }
}

/// Specifications down, points across.
fn specifications_table(
    ui: &mut Ui,
    (run, sheet): (Option<&crate::state::SimulationRun>, &Sheet),
    rows: &[usize],
    state: &mut TableState,
) -> Asked {
    let heads = point_heads(sheet);
    let mut columns = vec![
        Column::name("Specification", 160.0),
        Column::number("Limit", 112.0),
    ];
    columns.extend(sheet.points.iter().zip(&heads.heads).map(|(point, head)| {
        let width = fitted_standard_width(ui, head, []).max(VALUE_COLUMN_MIN_W);
        Column::number(head, width).tooltip(point_detail(point))
    }));
    let keys = rows
        .iter()
        .map(|row| RowKey::Number(*row as u64))
        .collect::<Vec<_>>();
    let copy = copy_asked(ui, SPECIFICATIONS_ID);
    let wash = failure_wash(&Tokens::get(ui.ctx()));
    // A copied row carries its least and its greatest value, as the exported
    // file does.
    let spread = |index: usize| {
        let row = &sheet.rows[rows[index]];
        let (low, high) = extremes(row).unzip();
        [low, high]
            .map(|value| value.map_or_else(String::new, |value| format_value(value, &row.unit)))
            .to_vec()
    };
    let response = DataTable::new(SPECIFICATIONS_ID, &columns, rows.len())
        .state(state)
        .keys(&keys)
        .freeze(LEADING)
        .bands(&heads.bands)
        .cell_selection()
        .max_height(ui.available_height())
        .standard_rows()
        .copy_selection(copy)
        .copied_only(CopiedOnly {
            after: LEADING - 1,
            heads: &["Min", "Max"],
            words: &spread,
        })
        .show(ui, |index| {
            let row = &sheet.rows[rows[index]];
            let name = Cell::text(&row.name);
            let mut cells = vec![
                if row.name == row.measurement {
                    name
                } else {
                    name.hint(&row.measurement)
                },
                limit_cell(row),
            ];
            cells.extend(row.cells.iter().map(|cell| reading_cell(row, cell, wash)));
            cells
        });
    // A cell names its point; a leading column, the point of the row's
    // worst value.
    let column = state
        .selection
        .as_ref()
        .and_then(|selection| selection.column);
    let cell_at = |row: usize| {
        let spec = *rows.get(row)?;
        let point = column
            .and_then(|column| column.checked_sub(LEADING))
            .filter(|point| *point < sheet.points.len())
            .or_else(|| sheet.rows.get(spec)?.worst.as_ref()?.point)
            .unwrap_or(0);
        Some((spec, point))
    };
    let opened = response
        .activate
        .and_then(&cell_at)
        .map(|(spec, point)| (CellAction::Open, spec, point));
    let menu = cell_menu(
        ui,
        SPECIFICATIONS_ID,
        response.context_menu,
        (run, sheet),
        cell_at,
    );
    Asked {
        act: opened.or(menu),
    }
}

#[cfg(test)]
mod tests;
