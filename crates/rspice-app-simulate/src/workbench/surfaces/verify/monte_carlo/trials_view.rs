//! The Trials view: the sheet of every trial's values. The Trial column
//! stands on the left, a column per specification scrolls sideways, each as
//! wide as its values with its name wrapping over them, and the Statistics
//! rows stay under the heads while the trials scroll under them:
//! each specification's limit, its trials drawn small, its yield, mean,
//! spread and failures. A trial's value is washed where it fails, over a
//! meter of how much of its limit it uses; a trial that fails any
//! specification is marked.

use std::hash::{Hash, Hasher};

use rspice_results::specification::MonteCarloSpecificationGate;
use rspice_results::verification::{Row, Sheet, Trial};

use super::model::{Campaign, Digest, margin_key, sheet_columns, sheet_trials};
use super::spark::Inks;
use super::yield_view::{count_cell, distribution_cell, reading_of, yield_meter};
use super::*;
use crate::ui::widgets::Outcome;
use crate::ui::widgets::table::{Group, Tone, fitted_standard_width, fitted_wrapping_width};

/// A specification column's least width: room for its small plot, and for
/// its yield's meter beside its figures.
const SPECIFICATION_LEAST_W: f32 = 96.0;
/// The Distribution row's height: a small plot a little taller than a row.
const DISTRIBUTION_ROW_H: f32 = 56.0;
/// The columns before the specifications': the mark and the trial's number.
pub(in super::super) const LEADING: usize = 2;

/// The Statistics rows, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Statistic {
    Limit,
    Distribution,
    Yield,
    Mean,
    StdDev,
    Fails,
    NoValue,
}

impl Statistic {
    const fn label(self) -> &'static str {
        match self {
            Self::Limit => "Limit",
            Self::Distribution => "Distribution",
            Self::Yield => "Yield",
            Self::Mean => "Mean",
            Self::StdDev => "Std dev",
            Self::Fails => "Fails",
            Self::NoValue => "No value",
        }
    }
}

/// The Statistics rows the sheet shows: No value only when a trial gave
/// none.
fn statistics(unfinished: bool) -> Vec<Statistic> {
    let mut shown = vec![
        Statistic::Limit,
        Statistic::Distribution,
        Statistic::Yield,
        Statistic::Mean,
        Statistic::StdDev,
        Statistic::Fails,
    ];
    if unfinished {
        shown.push(Statistic::NoValue);
    }
    shown
}

/// One specification's Statistics cell: of row `index` of the sheet.
fn statistic_cell(
    (index, row): (usize, &Row),
    (digest, point): (&Digest, Option<usize>),
    statistic: Statistic,
    (gate, inks): (&MonteCarloSpecificationGate, Inks),
) -> Cell {
    let Some(shown) = digest.facts(index, point) else {
        return Cell::empty();
    };
    let measured = shown.stats.count > 0;
    match statistic {
        Statistic::Limit => limit_runs_cell(row),
        Statistic::Distribution => {
            distribution_cell(shown.distribution.as_ref(), (inks, None), shown.trials)
        }
        Statistic::Yield => yield_meter(shown.yield_count, gate),
        Statistic::Mean if measured => reading_of(shown.stats.mean, &row.unit),
        Statistic::StdDev if measured => reading_of(shown.stats.std_dev, &row.unit),
        Statistic::Mean | Statistic::StdDev => Cell::empty(),
        Statistic::Fails => count_cell(shown.failing.len()),
        Statistic::NoValue => count_cell(shown.no_value),
    }
}

/// One trial's value of one specification: the number bright and its unit
/// muted, washed and in the failing tone where it fails, over a meter of how
/// much of its limit it uses; `No value` in the failing tone where the trial
/// gave none. Sorted by its margin, failing trials first.
fn trial_cell(row: &Row, trial: &Trial, wash: egui::Color32) -> Cell {
    let key = SortKey::Number(margin_key(row, trial));
    let Some(value) = trial.value else {
        return Cell::number("No value")
            .toned(Tone::Error)
            .wash(wash)
            .sort_by(key)
            .hint("The trial gave no value, which fails the limit.");
    };
    let mut cell = Cell::runs(reading(value, &row.unit)).sort_by(key);
    let tone = if trial.passing {
        Tone::Neutral
    } else {
        cell = cell.toned(Tone::Error).wash(wash);
        Tone::Error
    };
    if let Some(used) = used_fraction(row, value) {
        cell = cell.meter(used, tone);
    }
    match row.signed_margin(value) {
        Some(margin) => cell.hint(format!(
            "Margin {}",
            difference_text(margin, value, &row.unit)
        )),
        None => cell,
    }
}

/// The trial's number as the analysis requested it.
fn number_cell(trial: &Trial) -> Cell {
    trial.index().map_or_else(Cell::empty, |index| {
        Cell::number((index + 1).to_string()).sort_by(SortKey::Number(index as f64))
    })
}

/// Whether the bar `pick` was drawn for a specification of `campaign` at
/// `point`: the trials the Trials view lists alone while it shows them.
pub(in super::super) fn pick_applies(
    sheet: &Sheet,
    campaign: &Campaign,
    point: Option<usize>,
    pick: &MonteCarloPick,
) -> bool {
    pick.point == point
        && campaign
            .rows
            .iter()
            .any(|row| sheet.rows[*row].measurement == pick.measurement)
}

/// What the Trials view shows, and of which campaign and point.
pub(in super::super) struct TrialSheet<'s> {
    pub(in super::super) sheet: &'s Sheet,
    pub(in super::super) digest: &'s Digest,
    pub(in super::super) campaign: &'s Campaign,
    pub(in super::super) point: Option<usize>,
    /// The specifications shown, by their place in the sheet.
    pub(in super::super) columns: Vec<usize>,
    /// The trials listed, by their place in the campaign.
    pub(in super::super) trials: Vec<usize>,
}

impl<'s> TrialSheet<'s> {
    pub(in super::super) fn new(
        (sheet, digest): (&'s Sheet, &'s Digest),
        campaign: &'s Campaign,
        point: Option<usize>,
        session: &VerificationSessionState,
    ) -> Self {
        Self {
            sheet,
            digest,
            campaign,
            point,
            columns: sheet_columns(
                (sheet, digest),
                campaign,
                point,
                &session.monte_carlo_hidden,
            ),
            trials: {
                let mut trials = sheet_trials(campaign, point, session.monte_carlo_failing_only);
                if let Some(pick) = session
                    .monte_carlo_pick
                    .as_ref()
                    .filter(|pick| pick_applies(sheet, campaign, point, pick))
                {
                    trials.retain(|trial| pick.trials.contains(trial));
                }
                trials
            },
        }
    }

    /// A trial of the campaign as the first of its rows lists it.
    fn trial(&self, trial: usize) -> Option<&'s Trial> {
        let row = &self.sheet.rows[*self.campaign.rows.first()?];
        row.statistics.as_ref()?.trials.get(trial)
    }
}

/// The widths of the specification columns, each as wide as its Statistics
/// and its widest value need, its name wrapping over them at its spaces,
/// and never under a small plot's room. The plot and the yield's meter take
/// what room their column has. Kept while the run, the columns and the
/// trials stay the same, so a sheet of many thousand trials is measured
/// once.
fn widths(
    ui: &Ui,
    view: &TrialSheet<'_>,
    (shown, statistics_cells): (&[Statistic], &[Vec<Cell>]),
    key: u64,
) -> std::sync::Arc<Vec<f32>> {
    kept(ui.ctx(), "trials widths", key, || {
        measured_widths(ui, view, (shown, statistics_cells))
    })
}

/// [`widths`], measured.
fn measured_widths(
    ui: &Ui,
    view: &TrialSheet<'_>,
    (shown, statistics_cells): (&[Statistic], &[Vec<Cell>]),
) -> Vec<f32> {
    let wash = egui::Color32::TRANSPARENT;
    view.columns
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let row = &view.sheet.rows[*row];
            let longest = row.statistics.as_ref().map_or_else(Vec::new, |statistics| {
                longest_spellings(
                    view.trials
                        .iter()
                        .filter_map(|trial| statistics.trials.get(*trial))
                        .map(|trial| trial_cell(row, trial, wash))
                        .collect(),
                )
            });
            let column = LEADING + index;
            fitted_wrapping_width(
                ui,
                &row.name,
                shown
                    .iter()
                    .zip(statistics_cells)
                    .filter(|(statistic, _)| {
                        !matches!(statistic, Statistic::Distribution | Statistic::Yield)
                    })
                    .filter_map(|(_, cells)| cells.get(column))
                    .chain(longest.iter()),
            )
            .max(SPECIFICATION_LEAST_W)
        })
        .collect()
}

/// What the reader did in the Trials view.
#[derive(Debug, Default)]
pub(in super::super) struct TrialsAsked {
    /// The specification whose head or Statistics cell the reader chose, by
    /// its place in the sheet.
    pub(in super::super) specification: Option<usize>,
    /// The trial the reader chose, by its place in the campaign.
    pub(in super::super) trial: Option<usize>,
    /// The trial whose results the reader asked to open, and the
    /// specification whose value they pointed at, by its place in the sheet.
    pub(in super::super) open: Option<(usize, Option<usize>)>,
}

/// Draw the Trials view.
pub(in super::super) fn trials_view(
    ui: &mut Ui,
    view: &TrialSheet<'_>,
    session: &mut VerificationSessionState,
    (gate, revision): (&MonteCarloSpecificationGate, u64),
) -> TrialsAsked {
    let mut asked = TrialsAsked::default();
    let t = Tokens::get(ui.ctx());
    let inks = Inks::of(&t);
    let wash = failure_wash(&t);
    let unfinished = view.digest.unfinished > 0;
    let shown = statistics(unfinished);
    let statistics_cells = shown
        .iter()
        .map(|statistic| {
            let mut cells = vec![Cell::empty(), Cell::text(statistic.label())];
            cells.extend(view.columns.iter().map(|row| {
                statistic_cell(
                    (*row, &view.sheet.rows[*row]),
                    (view.digest, view.point),
                    *statistic,
                    (gate, inks),
                )
            }));
            cells.push(Cell::empty());
            cells
        })
        .collect::<Vec<_>>();
    let key = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            revision,
            view.point,
            &view.columns,
            &view.trials,
            &view.campaign.rows,
        )
            .hash(&mut hasher);
        hasher.finish()
    };
    let widths = widths(ui, view, (&shown, &statistics_cells), key);
    // The Trial column holds the Statistics rows' names over the trials'
    // numbers.
    let trial_w = fitted_standard_width(
        ui,
        "Trial",
        statistics_cells.iter().filter_map(|cells| cells.get(1)),
    );
    let mut columns = vec![
        Column::words("", MARK_COLUMN_W).unsortable(),
        Column::words("Trial", trial_w),
    ];
    columns.extend(view.columns.iter().zip(widths.iter()).map(|(row, width)| {
        let row = &view.sheet.rows[*row];
        let column = Column::number(&row.name, *width);
        match limit_text(row) {
            limit if limit.is_empty() => column,
            limit => column.tooltip(format!(
                "Limit {limit}{}. Click to sort by margin, failing trials first.",
                guarded_words(row)
            )),
        }
    }));
    columns.push(Column::name("", 0.0).unsortable());
    let first_trial = shown.len();
    let groups = [
        Group::new("Statistics", 0).uncounted(),
        Group::new("Trials", first_trial),
    ];
    let tall = [(
        shown
            .iter()
            .position(|statistic| *statistic == Statistic::Distribution)
            .unwrap_or(0),
        DISTRIBUTION_ROW_H,
    )];
    let keys = shown
        .iter()
        .enumerate()
        .map(|(index, _)| RowKey::Text(format!("statistic {index}")))
        .chain(
            view.trials
                .iter()
                .map(|trial| RowKey::Number(*trial as u64)),
        )
        .collect::<Vec<_>>();
    let sorted = session.monte_carlo_trials_table.sort;
    let failing = |trial: usize| !view.campaign.passes(trial);
    let response = DataTable::new("verify.monte_carlo.trials", &columns, keys.len())
        .state(&mut session.monte_carlo_trials_table)
        .keys(&keys)
        .groups(&groups)
        .pin_first_group()
        .tall_rows(&tall)
        .freeze(LEADING)
        .standard_rows()
        .wrap_heads()
        .revision(key)
        .show(ui, |index| {
            if let Some(cells) = statistics_cells.get(index) {
                return cells.clone();
            }
            let trial = view.trials[index - first_trial];
            let mut cells = vec![
                if failing(trial) {
                    Cell::empty()
                        .outcome(Outcome::Failed)
                        .hint("Fails a specification")
                } else {
                    Cell::empty()
                },
                view.trial(trial).map_or_else(Cell::empty, number_cell),
            ];
            cells.extend(view.columns.iter().map(|row| {
                let row = &view.sheet.rows[*row];
                row.statistics
                    .as_ref()
                    .and_then(|statistics| statistics.trials.get(trial))
                    .map_or_else(Cell::empty, |trial| trial_cell(row, trial, wash))
            }));
            cells.push(Cell::empty());
            cells
        });
    let state = &mut session.monte_carlo_trials_table;
    // A head the reader sorted by is the specification they chose.
    if state.sort != sorted
        && let Some(sort) = state.sort
        && let Some(row) = sort
            .column
            .checked_sub(LEADING)
            .and_then(|column| view.columns.get(column))
    {
        asked.specification = Some(*row);
    }
    let lead = state.selection.clone();
    if let Some(lead) = lead.filter(|_| response.selection_changed || response.clicked.is_some()) {
        if lead.row < first_trial {
            // A Statistics row is not a trial: it chooses the specification
            // of the column the reader pointed at.
            state.selection = None;
            asked.specification = lead
                .column
                .and_then(|column| column.checked_sub(LEADING))
                .and_then(|column| view.columns.get(column))
                .copied()
                .or(asked.specification);
        } else {
            asked.trial = view.trials.get(lead.row - first_trial).copied();
        }
    }
    if let Some(row) = response.activate.filter(|row| *row >= first_trial) {
        // A double-click points at a value, and Enter acts on the cell the
        // selection is on.
        let column = response
            .double_clicked
            .filter(|cell| cell.row == row)
            .map_or_else(
                || {
                    state
                        .selection
                        .as_ref()
                        .and_then(|selection| selection.column)
                },
                |cell| cell.column,
            );
        let specification = column
            .and_then(|column| column.checked_sub(LEADING))
            .and_then(|column| view.columns.get(column))
            .copied();
        asked.open = view
            .trials
            .get(row - first_trial)
            .map(|trial| (*trial, specification));
    }
    asked
}

/// The Trials view as a file: the shown trials of the shown columns, each
/// value at full precision, under a line of the limits.
pub(in super::super) fn trials_csv(view: &TrialSheet<'_>) -> String {
    use rspice_formats::table::escape_csv_field as field;
    let mut head = vec![field("Trial")];
    head.extend(view.columns.iter().map(|row| {
        let row = &view.sheet.rows[*row];
        if row.unit.is_empty() {
            field(&row.name)
        } else {
            field(&format!("{} ({})", row.name, row.unit))
        }
    }));
    let mut limits = vec![field("Limit")];
    limits.extend(
        view.columns
            .iter()
            .map(|row| field(&limit_text(&view.sheet.rows[*row]))),
    );
    let mut lines = vec![head.join(","), limits.join(",")];
    for trial in &view.trials {
        let mut fields = vec![
            view.trial(*trial)
                .and_then(Trial::index)
                .map_or_else(String::new, |index| (index + 1).to_string()),
        ];
        fields.extend(view.columns.iter().map(|row| {
            view.sheet.rows[*row]
                .statistics
                .as_ref()
                .and_then(|statistics| statistics.trials.get(*trial))
                .map_or_else(String::new, |trial| {
                    trial
                        .value
                        .map_or_else(|| field("No value"), |value| value.to_string())
                })
        }));
        lines.push(fields.join(","));
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}
