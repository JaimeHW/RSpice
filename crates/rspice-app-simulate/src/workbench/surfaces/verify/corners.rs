//! Corners: every specification at every point the run solved.
//!
//! Corners opens with a specification a row and a point a column, as ADE
//! Assembler's Detail view lays a corner run out; the head names each point
//! without a legend: one band row for each coordinate that varies across the
//! run but the last, a run of equal neighbours under one span, and the head
//! row itself stating the last coordinate. Transposed, as the Detail-Transpose
//! view, a point is a row, under section bands, the nominal point first:
//! each point's mark and coordinates lead its row, every specification is a
//! column to sort by, and each one's limit, worst, least and greatest value
//! are pinned under the rows.
//!
//! Nothing here judges a value. Every cell is the verification sheet's, and
//! its colour is the sheet's status for it: a failure, an error and a value
//! near its limit are marked, a pass is neutral, a point outside the
//! specification's scope reads "n/a", and a point that gave nothing a dash.
//! A run-set sweep, a corner family and a sweep family are all points to the
//! sheet, so all of them fill this view.

use rspice_results::verification::{
    Cell as SheetCell, CellStatus, Point, PointAxis, PointSource, Row, RowStatus, Sheet,
};

use super::toolbar::{PageToolbar, RunChoice, Summary, ToolbarAction, empty_line};
use super::verdict::{Verdict, VerdictCell};
use super::*;
use crate::state::FamilyMemberId;
use crate::ui::widgets::table::{
    Cell, Column, ContextRequest, DataTable, RowKey, Selection, SortKey, Span, TableState, TextRun,
};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::requests::{SetFamilyFilter, ShowSweepOutput};
use crate::workbench::simulate::commands::SimulateCommand;

mod grouped;

use grouped::points_table;
pub(crate) use grouped::specification_facts;
pub(super) use grouped::{
    MARK_COLUMN_W, failure_wash, limit_runs, reading, reading_cell, used_fraction,
};

/// The transposed arrangement's table: a specification a row.
const SPECIFICATIONS_ID: &str = "verify.corners";

/// The transposed arrangement's leading columns: Specification, Limit, Min,
/// Max.
/// All four stay put while the points scroll, as ADE Assembler's Detail view
/// reads a specification's spread across the run before its corners: the
/// worst case is the row's answer, so it never scrolls out of view.
pub(super) const LEADING: usize = 4;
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

/// The specifications the transposed arrangement lists, by their place in
/// the sheet: every one, or only those with a failing cell.
pub(super) fn shown_specifications(sheet: &Sheet, failing_only: bool) -> Vec<usize> {
    (0..sheet.rows.len())
        .filter(|row| {
            !failing_only
                || sheet.rows[*row]
                    .cells
                    .iter()
                    .any(|cell| is_failing(cell.status))
        })
        .collect()
}

/// The points Corners lists as it opens: every one, or only those where some
/// specification fails.
pub(super) fn shown_points(sheet: &Sheet, failing_only: bool) -> Vec<usize> {
    (0..sheet.points.len())
        .filter(|point| {
            !failing_only
                || sheet.rows.iter().any(|row| {
                    row.cells
                        .get(*point)
                        .is_some_and(|cell| is_failing(cell.status))
                })
        })
        .collect()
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
pub(super) const TRACKED_HINT: &str = "Tracked: recorded, not judged.";

/// A limit's cell: its words in mono, the guard band on hover when it has
/// one, nothing for a specification that only tracks its value.
fn limit_cell(row: &Row) -> Cell {
    let text = limit_text(row);
    if text.is_empty() {
        return Cell::empty().hint(TRACKED_HINT);
    }
    with_guard_band(row, Cell::number(text))
}

/// `cell`, a limit's, saying on hover that the limit is tightened by its
/// guard band when it has one.
pub(super) fn with_guard_band(row: &Row, cell: Cell) -> Cell {
    if row.guard_band > 0.0 {
        cell.hint(format!(
            "Judged against the limit tightened by its guard band of {}.",
            format_bound(row.guard_band, &row.unit)
        ))
    } else {
        cell
    }
}

/// What a limit's margin is a share of: a one-sided limit's bound, half a
/// range; `None` for a specification that only tracks its value.
fn limit_scale(row: &Row) -> Option<f64> {
    match row.comparison.bounds() {
        (Some(bound), None) | (None, Some(bound)) => Some(bound.abs()),
        (Some(min), Some(max)) => Some((max - min) * 0.5),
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
    let guarded = if row.guard_band > 0.0 {
        format!(" guarded by {}", format_bound(row.guard_band, &row.unit))
    } else {
        String::new()
    };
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
    let points = format!("{} points", sheet.points.len());
    let failing_rows = shown_specifications(sheet, true).len();
    if failing_rows > 0 {
        let at = shown_points(sheet, true);
        let place = match at.as_slice() {
            [point] => point_name(&sheet.points[*point]),
            several => format!("{} points", several.len()),
        };
        let verb = if failing_rows == 1 { "fails" } else { "fail" };
        return Summary::failing(format!(
            "{points} \u{00b7} {failing_rows} {verb} at {place}"
        ));
    }
    let near = sheet
        .rows
        .iter()
        .filter(|row| row.cells.iter().any(|cell| cell.status == CellStatus::Near))
        .count();
    if near > 0 {
        return Summary::plain(format!("{points} \u{00b7} {near} near the limit"));
    }
    let judged = sheet
        .rows
        .iter()
        .filter(|row| {
            row.status
                .is_some_and(|status| status != RowStatus::Tracked)
        })
        .count();
    if judged > 0 {
        Summary::plain(format!(
            "{points} \u{00b7} {judged} specification{} pass",
            if judged == 1 { "" } else { "s" }
        ))
    } else {
        Summary::plain(points)
    }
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

/// Where in the run one cell's value came from: the analysis, and the member
/// of its family when the point is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Evidence {
    pub(super) analysis: usize,
    pub(super) sample: Option<usize>,
}

/// The analysis behind one cell: of those solved at the point, the one that
/// produces the specification, else one that measured it, else the first.
pub(super) fn evidence_at(
    run: &crate::state::SimulationRun,
    sheet: &Sheet,
    row: usize,
    point: usize,
) -> Option<Evidence> {
    let row = sheet.rows.get(row)?;
    let point = sheet.points.get(point)?;
    let at = run
        .analyses
        .iter()
        .enumerate()
        .filter_map(|(index, analysis)| {
            let provenance = analysis.provenance()?;
            let sample = match &point.source {
                PointSource::Member(member) => Some(
                    analysis
                        .family_metadata
                        .as_ref()?
                        .member_measurements()
                        .iter()
                        .position(|measured| same_member(&measured.member, member))?,
                ),
                PointSource::Attributed(record) => {
                    (provenance.pvt_point() == Some(record)).then_some(None)?
                }
                PointSource::Deck => provenance.pvt_point().is_none().then_some(None)?,
            };
            Some((
                Evidence {
                    analysis: index,
                    sample,
                },
                analysis,
            ))
        })
        .collect::<Vec<_>>();
    let produces = |analysis: &crate::state::AnalysisResult| {
        row.producing_analysis.is_some()
            && analysis
                .provenance()
                .map(|provenance| provenance.authored_source_instance_id())
                == row.producing_analysis
    };
    let measured =
        |(evidence, analysis): &(Evidence, &crate::state::AnalysisResult)| match evidence.sample {
            Some(sample) => analysis.family_metadata.as_ref().is_some_and(|family| {
                family
                    .member_measurements()
                    .get(sample)
                    .is_some_and(|member| member.evidence_for(&row.measurement).is_some())
            }),
            None => analysis
                .measurements
                .iter()
                .any(|measurement| measurement.name.eq_ignore_ascii_case(&row.measurement)),
        };
    at.iter()
        .find(|(_, analysis)| produces(analysis))
        .or_else(|| at.iter().find(|entry| measured(entry)))
        .or(at.first())
        .map(|(evidence, _)| *evidence)
}

/// Whether two family members are the same point: a corner by its label,
/// whichever place it had in its family, anything else by its identity.
fn same_member(left: &FamilyMemberId, right: &FamilyMemberId) -> bool {
    match (left, right) {
        (
            FamilyMemberId::Corner { label: left, .. },
            FamilyMemberId::Corner { label: right, .. },
        ) => left == right,
        _ => left == right,
    }
}

/// Open one analysis of the run Verify reads in Results, narrowed to one
/// member of its family when `sample` names one.
pub(super) fn open_in_results(cx: &mut Cx<'_, SimulateFeature>, evidence: Evidence) {
    if !cx.model.simulation.select_analysis(evidence.analysis) {
        record_action(
            &mut cx.state.verification,
            Err("Nothing was opened: the analysis is no longer in this run.".to_owned()),
        );
        return;
    }
    record_action(&mut cx.state.verification, Ok(()));
    cx.wb.activate(crate::workbench::state::Workspace::Results);
    if let Some(sample) = evidence.sample {
        // The family form seeds its filter when its command opens it, so the
        // member is narrowed to once that command has run.
        cx.wb
            .outbox
            .push(SetFamilyFilter(format!("sample = {}", sample + 1)));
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

/// What the inspector states of the selected Corners cell: the point's
/// conditions, then what it gave the specification and where that came from.
pub(crate) fn point_facts(model: &Model, session: &VerificationSessionState) -> Vec<FactSection> {
    let Some(sheet) = model.simulation.verification_sheet() else {
        return Vec::new();
    };
    let Some(selected) = selected_point(sheet, session) else {
        return Vec::new();
    };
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
    let mut sections = vec![FactSection {
        title: point_name(point),
        rows: conditions,
    }];
    if selected.row.is_none() && !sheet.rows.is_empty() {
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
    if let Some(row_index) = selected.row {
        let row = &sheet.rows[row_index];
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
        let limit = limit_text(row);
        if !limit.is_empty() {
            rows.push(("Limit".to_owned(), limit));
        }
        if let Some(status) = judged_status(row, cell) {
            rows.push(("Status".to_owned(), status_word(status).to_owned()));
        }
        if let Some(analysis) = model.simulation.active_run().and_then(|run| {
            let evidence = evidence_at(run, sheet, row_index, selected.point)?;
            run.analyses.get(evidence.analysis)
        }) {
            rows.push(("Analysis".to_owned(), analysis.label.clone()));
        }
        sections.push(FactSection {
            title: row.name.clone(),
            rows,
        });
    }
    sections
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
        let plots = cell.zip(run).is_some_and(|((spec, point), run)| {
            evidence_at(run, sheet, spec, point).is_some_and(|evidence| {
                sheet
                    .rows
                    .get(spec)
                    .and_then(|row| sweep_output(run, row, evidence))
                    .is_some()
            })
        });
        let mut items = Vec::new();
        if cell.is_some() {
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
            Summary::plain(format!("{points} points"))
        } else {
            corners_summary(sheet)
        };
        summary.of_run(cx.model.changed_since_shown_run())
    });
    let output = PageToolbar {
        title: VerificationPage::Corners.label(),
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
            "This run solved one point. Add model section, supply or temperature rows on \
             Corners & sweeps to verify across corners."
        } else {
            "No run to verify across corners. Add model section, supply or temperature rows on \
             Corners & sweeps, then run the test."
        };
        if empty_line(ui, text, Some("Open Corners & sweeps")) {
            cx.execute(SimulateCommand::Page(crate::state::SimulationPage::RunSet).key());
        }
        return;
    };
    if sheet.rows.is_empty() {
        let text = format!("No specification to verify across these {points} points.");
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
            &format!("Nothing fails across these {points} points."),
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
        let evidence = evidence_at(run, sheet, row, point)?;
        let output = (action == CellAction::Plot)
            .then(|| sweep_output(run, sheet.rows.get(row)?, evidence))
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

/// The width a value column needs for its head.
fn value_column_width(ui: &Ui, head: &str) -> f32 {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Medium);
    let measured = ui
        .painter()
        .layout_no_wrap(head.to_owned(), font, t.color.text)
        .size()
        .x;
    (measured + 24.0).max(VALUE_COLUMN_MIN_W)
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
        Column::number("Min", 96.0),
        Column::number("Max", 96.0),
    ];
    columns.extend(sheet.points.iter().zip(&heads.heads).map(|(point, head)| {
        Column::number(head, value_column_width(ui, head)).tooltip(point_detail(point))
    }));
    let keys = rows
        .iter()
        .map(|row| RowKey::Number(*row as u64))
        .collect::<Vec<_>>();
    let copy = copy_asked(ui, SPECIFICATIONS_ID);
    let response = DataTable::new(SPECIFICATIONS_ID, &columns, rows.len())
        .state(state)
        .keys(&keys)
        .freeze(LEADING)
        .bands(&heads.bands)
        .cell_selection()
        .max_height(ui.available_height())
        .copy_selection(copy)
        .show(ui, |index| {
            let row = &sheet.rows[rows[index]];
            let number = |value: f64| {
                Cell::number(format_value(value, &row.unit)).sort_by(SortKey::Number(value))
            };
            let (low, high) = extremes(row)
                .map_or((Cell::absent(), Cell::absent()), |(low, high)| {
                    (number(low), number(high))
                });
            let name = Cell::text(&row.name);
            let mut cells = vec![
                if row.name == row.measurement {
                    name
                } else {
                    name.hint(&row.measurement)
                },
                limit_cell(row),
                low,
                high,
            ];
            cells.extend(row.cells.iter().map(|cell| value_cell(row, cell)));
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
