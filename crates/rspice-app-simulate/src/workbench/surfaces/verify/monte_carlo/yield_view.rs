//! The Yield view: one row per specification, under a band per analysis it
//! measures, or per point and campaign where the trials split; its limit
//! entered in its cell, its trials drawn small, its yield on a meter, then
//! the interval, the distribution's mean, spread and capability, and how many
//! trials failed it.

use std::sync::Arc;

use egui::{Rect, Vec2, vec2};

use rspice_results::specification::MonteCarloSpecificationGate;
use rspice_results::verification::{Row, Sheet};

use super::explore::marked_value;
use super::model::{Digest, TrialKey, YieldBand, YieldRow, no_value};
use super::spark::{Distribution, Inks, bounds_of, distribution, paint_spark};
use super::*;
use crate::ui::widgets::Outcome;
use crate::ui::widgets::table::{
    CELL_PAD, Group, PAINTING_INSET, TextRun, Tone, fitted_standard_width, spare_width,
};

/// The column a limit is entered in.
pub(in super::super) const LIMIT_COLUMN: usize = 2;
/// A row's histogram: the size a 1600-point page gives it among twenty
/// specifications, kept at every page width and row height.
const HISTOGRAM_SIZE: Vec2 = vec2(148.0, ROW_LEAST_H - 2.0 * PAINTING_INSET);
/// The Distribution column: its histogram between the cell's pads.
const DISTRIBUTION_W: f32 = HISTOGRAM_SIZE.x + 2.0 * CELL_PAD;
/// The least and greatest height of a row, which carries a small plot: rows
/// grow toward the greatest while every row fits the page.
const ROW_LEAST_H: f32 = 32.0;
const ROW_MOST_H: f32 = 40.0;

/// The Distribution column, which draws its cells and sorts by none.
const DISTRIBUTION_COLUMN: usize = 3;

/// A row's trials binned for its picture, at the point it states, on a
/// log axis when `log`.
pub(in super::super) fn row_distribution(
    row: &Row,
    shown: &Population<'_>,
    log: bool,
) -> Option<Distribution> {
    distribution(&shown.samples(), &bounds_of(&row.comparison), log)
}

/// A Distribution cell: the trials drawn small, at `size` in the middle of
/// the cell or across it, the chosen trial's value `mark` ticked on them, the
/// words saying what the picture shows.
pub(in super::super) fn distribution_cell(
    model: Option<&Arc<Distribution>>,
    (inks, mark): (Inks, Option<f64>),
    trials: usize,
    size: Option<Vec2>,
) -> Cell {
    let words = format!("Histogram of {trials} trials");
    match model {
        Some(model) => {
            let model = Arc::clone(model);
            Cell::text(words).painted(move |painter, room| {
                let room = size.map_or(room, |size| {
                    Rect::from_center_size(room.center(), size.min(room.size()))
                });
                paint_spark(painter, room, &model, (inks, mark));
            })
        }
        None => Cell::empty(),
    }
}

/// A yield on its meter, the figures beside it; in the failing tone when it
/// does not hold under `gate`, its interval on hover.
pub(in super::super) fn yield_meter(
    count: Option<YieldCount>,
    gate: &MonteCarloSpecificationGate,
) -> Cell {
    let Some(count) = count.filter(|count| count.total > 0) else {
        return Cell::empty();
    };
    let figure = super::model::yield_figure(&count);
    let cell = Cell::progress(
        format!("{figure} %"),
        Some((count.percent() / 100.0) as f32),
        vec![TextRun::Value(figure), TextRun::Muted(" %".to_owned())],
    )
    .sort_by(SortKey::Number(count.percent()))
    .hint(format!(
        "{} of {} trials pass{}",
        count.passing,
        count.total,
        count
            .interval
            .map(|interval| format!(" \u{00b7} {} (Wilson)", interval_text(interval)))
            .unwrap_or_default()
    ));
    if yield_holds(&count, gate) {
        cell
    } else {
        cell.toned(Tone::Error)
    }
}

/// A Wilson interval as its column states it: `80–97 %`, whole percent
/// across a wide one.
fn interval_cell(count: Option<YieldCount>) -> Cell {
    let Some((low, high)) = count.and_then(|count| count.interval) else {
        return Cell::empty();
    };
    let whole = high - low >= 5.0;
    let figure = |value: f64| {
        if whole {
            format!("{value:.0}")
        } else {
            format!("{value:.1}")
        }
    };
    Cell::runs(vec![
        TextRun::Value(figure(low)),
        TextRun::Muted("\u{2013}".to_owned()),
        TextRun::Value(figure(high)),
        TextRun::Muted(" %".to_owned()),
    ])
    .sort_by(SortKey::Number(low))
}

/// A count of trials, in the failing tone when there are any.
pub(in super::super) fn count_cell(count: usize) -> Cell {
    let cell = Cell::number(count.to_string()).sort_by(SortKey::Number(count as f64));
    if count > 0 {
        cell.toned(Tone::Error)
    } else {
        cell
    }
}

/// A statistic as a value and its muted unit.
pub(in super::super) fn reading_of(value: f64, unit: &str) -> Cell {
    if value.is_finite() {
        Cell::runs(reading(value, unit)).sort_by(SortKey::Number(value))
    } else {
        Cell::empty()
    }
}

/// The table's cells for one row, the No value column among them when
/// `unfinished`.
fn row_cells(
    (sheet, digest): (&Sheet, &Digest),
    (at, marked): (YieldRow, Option<TrialKey>),
    gate: &MonteCarloSpecificationGate,
    (inks, unfinished, editable): (Inks, bool, Option<bool>),
) -> Vec<Cell> {
    let row = &sheet.rows[at.row];
    let Some(shown) = digest.facts(at.row, at.point) else {
        return Vec::new();
    };
    let measured = shown.stats.count > 0;
    let holds = shown
        .yield_count
        .is_none_or(|count| yield_holds(&count, gate));
    let mark = if holds {
        Cell::empty()
    } else {
        Cell::empty().outcome(Outcome::Failed).hint("Fails")
    };
    let limit = {
        let text = limit_text(row);
        let cell = if text.is_empty() {
            Cell::empty().hint(TRACKED_HINT)
        } else {
            Cell::runs(limit_runs(&text))
        };
        match editable {
            None => cell,
            Some(true) => cell.editable(),
            Some(false) => {
                cell.hint("A limit bounds a measurement, and this one's name is not one.")
            }
        }
    };
    let log = digest.log(at.row);
    let stat = |value: f64| {
        if measured {
            reading_of(value, &row.unit)
        } else {
            Cell::empty()
        }
    };
    let cpk = if log {
        Cell::number("\u{2014}")
            .hint("Its values span decades, where a normal capability does not apply.")
    } else {
        shown
            .stats
            .cpk
            .filter(|cpk| measured && cpk.is_finite())
            .map_or_else(Cell::empty, |cpk| {
                Cell::number(format!("{cpk:.2}")).sort_by(SortKey::Number(cpk))
            })
    };
    let mut cells = vec![
        mark,
        Cell::text(&row.name),
        limit,
        distribution_cell(
            shown.distribution.as_ref(),
            (
                inks,
                marked_value((sheet, digest), at.row, at.point, marked),
            ),
            shown.trials,
            Some(HISTOGRAM_SIZE),
        ),
        yield_meter(shown.yield_count, gate),
        interval_cell(shown.yield_count),
        stat(shown.stats.mean),
        stat(shown.stats.std_dev),
        cpk,
        count_cell(shown.failing.len()),
    ];
    if unfinished {
        cells.push(count_cell(shown.no_value));
    }
    cells
}

/// The Yield view's rows in order and the bands over them.
fn flatten(bands: &[YieldBand]) -> (Vec<YieldRow>, Vec<Group>) {
    let mut rows = Vec::new();
    let mut groups = Vec::new();
    for band in bands {
        if !band.label.is_empty() {
            groups.push(Group::new(&band.label, rows.len()).facts(band.facts.clone(), band.tone));
        }
        rows.extend(band.rows.iter().copied());
    }
    (rows, groups)
}

/// The Yield view's columns, each as wide as its widest head or cell and
/// the Distribution column as wide as its histograms; width over goes to an
/// empty column after the last, rather than stretch the histograms or a
/// column of figures. Says whether that empty column stands.
pub(super) fn columns(ui: &Ui, cells: &[Vec<Cell>], unfinished: bool) -> (Vec<Column>, bool) {
    let fit = |head: &str, column: usize| {
        fitted_standard_width(ui, head, cells.iter().filter_map(|row| row.get(column)))
    };
    let mut columns = vec![
        Column::words("", MARK_COLUMN_W).unsortable(),
        Column::words("Specification", fit("Specification", 1)),
        Column::number("Limit", fit("Limit", 2))
            .tooltip("The plan's limit on this measurement. Click to enter one."),
        Column::words("Distribution", DISTRIBUTION_W).unsortable(),
        Column::number("Yield", fit("Yield", 4)),
        Column::number("95 % CI", fit("95 % CI", 5))
            .tooltip("The Wilson 95 % confidence interval on the yield."),
        Column::number("Mean", fit("Mean", 6)),
        Column::number("Std dev", fit("Std dev", 7)),
        Column::number("Cpk", fit("Cpk", 8)),
        Column::number("Fails", fit("Fails", 9))
            .tooltip("Trials that fail the limit; a trial that gave no value fails it."),
    ];
    if unfinished {
        columns.push(Column::number("No value", fit("No value", 10)).tooltip(
            "Trials that gave no value: left out of every statistic, and counted as failing.",
        ));
    }
    debug_assert_eq!(columns[DISTRIBUTION_COLUMN].head(), "Distribution");
    let spare = spare_width(ui, &columns) > 0.0;
    if spare {
        columns.push(Column::name("", 0.0).unsortable());
    }
    (columns, spare)
}

/// How tall a row is: as tall as the page lets every row be, between the
/// least a small plot reads at and the most a row should take.
fn row_height(ui: &Ui, rows: usize, bands: usize) -> f32 {
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    let room = ui.available_height() - lines.head - lines.row * bands as f32;
    (room / rows.max(1) as f32)
        .floor()
        .clamp(ROW_LEAST_H, ROW_MOST_H)
}

/// What the reader did in the Yield view.
#[derive(Debug, Default)]
pub(in super::super) struct YieldAsked {
    /// The row the reader chose.
    pub(in super::super) chosen: Option<YieldRow>,
    /// The row selected, chosen this frame or before.
    pub(in super::super) selected: Option<YieldRow>,
    /// A limit entered and applied: what was typed, its comparison and unit.
    pub(in super::super) committed: Option<(
        YieldLimitDraft,
        rspice_results::specification::SpecificationComparison,
        String,
    )>,
}

/// Draw the Yield view.
pub(in super::super) fn yield_view(
    ui: &mut Ui,
    (model, digest): (&Model, &Digest),
    session: &mut VerificationSessionState,
    gate: &MonteCarloSpecificationGate,
) -> YieldAsked {
    let mut asked = YieldAsked::default();
    let Some(sheet) = model.simulation.verification_sheet() else {
        return asked;
    };
    let entry_allowed = verification_plan_id(model).is_some()
        && verification_evidence_domain(model).answers_a_plan_limit();
    let bands = super::model::yield_bands(model, (sheet, digest), gate);
    let (rows, groups) = flatten(&bands);
    if rows.is_empty() {
        return asked;
    }
    let unfinished = digest.unfinished > 0;
    let inks = Inks::of(&Tokens::get(ui.ctx()));
    let nameable = |row: &Row| {
        rspice_vocabulary::text_validation::validate_parameter_name(&row.measurement).is_ok()
    };
    let cells = rows
        .iter()
        .map(|at| {
            let editable = entry_allowed.then(|| nameable(&sheet.rows[at.row]));
            row_cells(
                (sheet, digest),
                (*at, session.monte_carlo_marked),
                gate,
                (inks, unfinished, editable),
            )
        })
        .collect::<Vec<_>>();
    let (columns, spare_column) = columns(ui, &cells, unfinished);
    let keys = rows
        .iter()
        .map(|at| RowKey::Number(at.key()))
        .collect::<Vec<_>>();
    // Nothing chosen, the view chooses the first row whose yield does not
    // hold, else the first.
    let chosen_row = |session: &VerificationSessionState| {
        let Some(RowKey::Number(key)) = session.monte_carlo_table.selected_key() else {
            return None;
        };
        rows.iter().position(|at| at.key() == *key)
    };
    if chosen_row(session).is_none() {
        let first = rows
            .iter()
            .position(|at| {
                digest
                    .facts(at.row, at.point)
                    .and_then(|facts| facts.yield_count)
                    .is_some_and(|count| !yield_holds(&count, gate))
            })
            .unwrap_or(0);
        session
            .monte_carlo_table
            .select(first, Some(keys[first].clone()));
        asked.chosen = Some(rows[first]);
    }
    let mut draft = session.yield_limit_draft.take().filter(|draft| {
        entry_allowed
            && rows
                .iter()
                .any(|at| sheet.rows[at.row].measurement == draft.output)
    });
    let editor = draft.as_mut().and_then(|draft| {
        Some(CellEditor {
            row: rows
                .iter()
                .position(|at| sheet.rows[at.row].measurement == draft.output)?,
            column: LIMIT_COLUMN,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let height = row_height(ui, rows.len(), groups.len());
    let response = DataTable::new("verify.monte_carlo", &columns, rows.len())
        .state(&mut session.monte_carlo_table)
        .keys(&keys)
        .groups(&groups)
        .freeze(2)
        .standard_rows()
        .row_height(height)
        .revision(model.simulation.verification_revision())
        .editing(editor)
        .show(ui, |index| {
            let mut row = cells[index].clone();
            if spare_column {
                row.push(Cell::empty());
            }
            row
        });
    if response.selection_changed || response.clicked.is_some() {
        asked.chosen = chosen_row(session).map(|index| rows[index]);
    }
    if let Some((index, _)) = response.edit {
        let row = &sheet.rows[rows[index].row];
        let seed = limit_text(row);
        draft = Some(YieldLimitDraft {
            output: row.measurement.clone(),
            text: seed.clone(),
            seed,
            focus: true,
        });
    }
    match response.edited {
        Some(EditOutcome::Cancel) => draft = None,
        Some(EditOutcome::Commit) => {
            asked.committed = draft
                .take()
                .filter(|open| open.text.trim() != open.seed.trim())
                .and_then(|open| {
                    let row = sheet
                        .rows
                        .iter()
                        .find(|row| row.measurement == open.output)?;
                    Some((open, row.comparison.clone(), row.unit.clone()))
                });
        }
        None => {}
    }
    session.yield_limit_draft = draft;
    asked.selected = chosen_row(session).map(|index| rows[index]);
    asked
}

/// The Yield view as a file: a line per row, every column at full
/// precision, the point and campaign each row states when they split.
pub(in super::super) fn yield_csv(
    model: &Model,
    (sheet, digest): (&Sheet, &Digest),
    gate: &MonteCarloSpecificationGate,
) -> String {
    use rspice_formats::table::escape_csv_field as field;
    let bands = super::model::yield_bands(model, (sheet, digest), gate);
    let banded = bands
        .iter()
        .any(|band| band.rows.iter().any(|at| at.point.is_some()))
        || digest.campaigns.len() > 1;
    let mut head = vec!["Specification"];
    if banded {
        head.push("Band");
    }
    head.extend([
        "Limit",
        "Unit",
        "Trials",
        "Passing",
        "Yield (%)",
        "CI low (%)",
        "CI high (%)",
        "Mean",
        "Std dev",
        "Median",
        "Minimum",
        "Maximum",
        "Cpk",
        "Fails",
        "No value",
    ]);
    let mut lines = vec![
        head.iter()
            .map(|head| field(head))
            .collect::<Vec<_>>()
            .join(","),
    ];
    let number = |value: Option<f64>| {
        value
            .filter(|value| value.is_finite())
            .map_or_else(String::new, |value| value.to_string())
    };
    for band in &bands {
        for at in &band.rows {
            let row = &sheet.rows[at.row];
            let Some(shown) = row
                .statistics
                .as_ref()
                .and_then(|statistics| population(statistics, at.point))
            else {
                continue;
            };
            let measured = shown.distribution.count > 0;
            let stat = |value: f64| number(measured.then_some(value));
            let count = shown.yield_count;
            let mut fields = vec![field(&row.name)];
            if banded {
                fields.push(field(&band.label));
            }
            fields.extend([
                field(&limit_text(row)),
                field(&row.unit),
                shown.trials.len().to_string(),
                count.map_or_else(String::new, |count| count.passing.to_string()),
                number(count.map(|count| count.percent())),
                number(count.and_then(|count| count.interval).map(|(low, _)| low)),
                number(count.and_then(|count| count.interval).map(|(_, high)| high)),
                stat(shown.distribution.mean),
                stat(shown.distribution.std_dev),
                stat(shown.distribution.median),
                stat(shown.distribution.min),
                stat(shown.distribution.max),
                number(
                    shown
                        .distribution
                        .cpk
                        .filter(|_| measured && !digest.log(at.row)),
                ),
                shown.failing().len().to_string(),
                no_value(&shown).to_string(),
            ]);
            lines.push(fields.join(","));
        }
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}
