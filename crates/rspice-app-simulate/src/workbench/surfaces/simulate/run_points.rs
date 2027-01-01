//! The run set's points as a table a reader ticks: one row per point, with
//! its number, the named corner it belongs to and its value on every axis,
//! each value in the primary text and its unit muted, narrowed by what is
//! typed in its filter. Run at picks an analysis's points from it, and the
//! Corners & sweeps page shows every point of the run set in it, so the two
//! show the same rows.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use super::analysis_list::source_unit;
use crate::ui::widgets::table::{
    Align as ColumnAlign, Cell, Column, DataTable, RowKey, SortKey, TableState, TextRun,
    fitted_standard_width,
};
use crate::workbench::app_state::Model;
use crate::workbench::surfaces::axis_values;
use egui::Ui;
use rspice_results::number_format::{
    fmt_si_significant, grouped_count, prefixed_number, unit_takes_prefix,
};
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::{
    self, RangeSpacing, RunSetDimension, RunSetDimensionKind, RunSetPoint, RunSetState,
    RunSetValue, WrittenValues,
};

/// One point's value on one axis, as its cell shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct PointValue {
    /// The number as it was written, without its prefix or the axis's unit.
    pub text: String,
    /// The prefix and the axis's unit, muted after the value: `mV`.
    pub unit: Option<String>,
    /// The number the run reads, which the column sorts by.
    pub number: Option<f64>,
}

impl PointValue {
    /// `value` on `dimension`, whose values are in `unit`. A value a range
    /// made is written as the range is, and a prefix stands with the unit,
    /// so a column reads `0.9 V`, `1.0 V` and `8 µA`.
    fn of(dimension: &RunSetDimension, value: &RunSetValue, unit: Option<&'static str>) -> Self {
        if let Some((text, prefix)) = range_words(dimension, value, unit) {
            let (text, unit) = match unit {
                Some(unit) => (text, Some(format!("{prefix}{unit}"))),
                None => (format!("{text}{}", written_prefix(&prefix)), None),
            };
            return Self {
                text,
                unit,
                number: value.canonical,
            };
        }
        let written = value.lexical.as_str();
        let bare = unit
            .and_then(|unit| written.trim().strip_suffix(unit))
            .map_or(written, str::trim_end)
            .trim();
        let (text, unit) = match (unit, split_prefix(bare)) {
            (Some(unit), Some((number, prefix))) => (number, Some(format!("{prefix}{unit}"))),
            (Some(unit), None) if bare.parse::<f64>().is_ok() => (bare, Some(unit.to_owned())),
            // Words the axis's unit cannot follow are shown as written.
            _ => (written, None),
        };
        Self {
            text: text.to_owned(),
            unit,
            number: value.canonical,
        }
    }

    /// What a source with the share `share` of a Supply row's `value` is set
    /// to: the value as written where it is all of it, else its own voltage.
    fn share(
        dimension: &RunSetDimension,
        value: &RunSetValue,
        unit: Option<&'static str>,
        share: f64,
    ) -> Self {
        let whole = Self::of(dimension, value, unit);
        let number = whole.number.map(|number| number * share);
        match number {
            _ if share == 1.0 => whole,
            Some(_) if share == -1.0 => Self {
                text: whole
                    .text
                    .strip_prefix('-')
                    .map_or_else(|| format!("-{}", whole.text), str::to_owned),
                number,
                ..whole
            },
            Some(volts) => Self {
                text: axis_values::rounded(volts),
                unit: unit.map(str::to_owned),
                number,
            },
            None => whole,
        }
    }

    /// The value with its unit, as it reads: `125 °C`.
    #[must_use]
    pub fn shown(&self) -> String {
        match &self.unit {
            Some(unit) if self.text.is_empty() => unit.clone(),
            Some(unit) => format!("{} {unit}", self.text),
            None => self.text.clone(),
        }
    }

    /// Its cell: the value in the primary text, its unit muted.
    fn cell(&self) -> Cell {
        let mut runs = Vec::with_capacity(2);
        if !self.text.is_empty() || self.unit.is_none() {
            runs.push(TextRun::Value(self.text.clone()));
        }
        if let Some(unit) = &self.unit {
            let gap = if self.text.is_empty() { "" } else { " " };
            runs.push(TextRun::Muted(format!("{gap}{unit}")));
        }
        let cell = Cell::runs(runs);
        match self.number {
            Some(number) => cell.sort_by(SortKey::Number(number)),
            None => cell,
        }
    }
}

/// The prefixes a number may be written with, as written (in lower case)
/// and as a unit is prefixed, with what each multiplies by.
const PREFIXES: [(&str, &str, f64); 10] = [
    ("meg", "M", 1e6),
    ("t", "T", 1e12),
    ("g", "G", 1e9),
    ("k", "k", 1e3),
    ("m", "m", 1e-3),
    ("u", "\u{b5}", 1e-6),
    ("\u{b5}", "\u{b5}", 1e-6),
    ("n", "n", 1e-9),
    ("p", "p", 1e-12),
    ("f", "f", 1e-15),
];

/// `text` as a number and the prefix it ends in, as a unit is prefixed:
/// `("8", "µ")` for `8u`. None when it ends in no prefix, or what comes
/// before the prefix is not a number.
fn split_prefix(text: &str) -> Option<(&str, &'static str)> {
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        return None;
    }
    PREFIXES.iter().find_map(|(written, symbol, _)| {
        let number = lower.strip_suffix(written)?;
        number.parse::<f64>().ok()?;
        Some((&text[..number.len()], *symbol))
    })
}

/// A unit's prefix `symbol` as a number without a unit is written with it:
/// `u` for `µ`.
fn written_prefix(symbol: &str) -> &str {
    PREFIXES
        .iter()
        .find(|(_, held, _)| *held == symbol)
        .map_or(symbol, |(written, _, _)| *written)
}

/// The number of `value` as the range that made it writes it, and the prefix
/// its unit takes. A range in steps writes as many decimals as its start,
/// stop and step take, in the prefix they share: `1.0` for the middle point
/// of `0.9 to 1.1 step 0.1`. A counted range or one by the decade writes
/// significant digits ([`significant_words`]). None for a value the axis
/// lists, a corner's value, or a range in steps whose ends are written in
/// different prefixes.
fn range_words(
    dimension: &RunSetDimension,
    value: &RunSetValue,
    unit: Option<&str>,
) -> Option<(String, String)> {
    let WrittenValues::Range {
        start,
        stop,
        spacing,
    } = dimension.written()
    else {
        return None;
    };
    // Only a value of the axis's own was made by the range; a corner holds
    // its own, as written.
    let values = dimension.values();
    let at = std::ptr::from_ref(value)
        .addr()
        .checked_sub(values.as_ptr().addr())?
        / std::mem::size_of::<RunSetValue>();
    values.get(at).filter(|own| std::ptr::eq(*own, value))?;
    let number = value.canonical?;
    // A bound as a count of decimals and the prefix it is written in.
    let part = |text: &str| -> Option<(usize, &'static str, f64)> {
        let bare = unit
            .and_then(|unit| text.trim().strip_suffix(unit))
            .unwrap_or(text)
            .trim();
        let (mantissa, symbol, scale) = match split_prefix(bare) {
            Some((mantissa, symbol)) => {
                let scale = PREFIXES
                    .iter()
                    .find(|(_, held, _)| *held == symbol)
                    .map_or(1.0, |(_, _, scale)| *scale);
                (mantissa, symbol, scale)
            }
            None => (bare, "", 1.0),
        };
        if mantissa.contains(['e', 'E']) || mantissa.parse::<f64>().is_err() {
            return None;
        }
        let decimals = mantissa
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        Some((decimals, symbol, scale))
    };
    let ends = part(start)
        .zip(part(stop))
        .filter(|(start, stop)| start.1 == stop.1);
    match spacing {
        RangeSpacing::Step { step } => {
            let ((start_decimals, symbol, scale), (stop_decimals, ..)) = ends?;
            let (step_decimals, step_symbol, _) = part(step)?;
            if step_symbol != symbol {
                return None;
            }
            let decimals = start_decimals.max(stop_decimals).max(step_decimals);
            let rounded = format!("{:.decimals$}", number / scale);
            // A point a step lands on beside zero reads as zero, unsigned.
            let words = if rounded.trim_start_matches(['-', '0', '.']).is_empty() {
                format!("{:.decimals$}", 0.0)
            } else {
                rounded
            };
            Some((words, symbol.to_owned()))
        }
        RangeSpacing::Count { .. } | RangeSpacing::PerDecade { .. } => Some(significant_words(
            values,
            at,
            ends.map(|((_, symbol, scale), _)| (symbol, scale)),
            unit.is_none_or(unit_takes_prefix),
        )),
    }
}

/// The number of `values[at]`, a point of a counted range or of one by the
/// decade, and its prefix: four significant digits, or as many more as tell
/// it from the points beside it. The whole range stays in the prefix its ends
/// are written in, `shared`, where both read well in it; otherwise each
/// point takes the prefix of its own size, if its unit takes any.
fn significant_words(
    values: &[RunSetValue],
    at: usize,
    shared: Option<(&'static str, f64)>,
    prefixed: bool,
) -> (String, String) {
    let number_at = |at: usize| values.get(at).and_then(|value| value.canonical);
    let number = number_at(at).unwrap_or_default();
    let apart = [at.checked_sub(1), at.checked_add(1)]
        .into_iter()
        .filter_map(|beside| Some((number_at(beside?)? - number).abs()))
        .filter(|apart| *apart > 0.0)
        .fold(f64::INFINITY, f64::min);
    let decade = |size: f64| size.abs().log10().floor() as i32;
    let digits = if number == 0.0 || apart.is_infinite() {
        4
    } else {
        (decade(number) - decade(apart) + 2).clamp(4, 15) as usize
    };
    let reads_well = |scale: f64| {
        [number_at(0), number_at(values.len() - 1)]
            .into_iter()
            .flatten()
            .all(|end| end == 0.0 || (1e-3..1e6).contains(&(end.abs() / scale)))
    };
    let words = match shared.filter(|(_, scale)| reads_well(*scale)) {
        Some((symbol, scale)) => fmt_si_significant(number / scale, "", digits) + symbol,
        None if prefixed => prefixed_number(number, digits),
        None => fmt_si_significant(number, "", digits),
    }
    .replace('\u{2212}', "-");
    let digits_end = words.trim_end_matches(char::is_alphabetic).len();
    (
        words[..digits_end].to_owned(),
        words[digits_end..].to_owned(),
    )
}

/// One point of the run set, as its row shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct PointRow {
    /// The point's stable identity: what a choice of points stores.
    pub key: String,
    /// Its place in the run set's order, from 1.
    pub number: usize,
    /// The named corner the point belongs to.
    pub corner: Option<String>,
    /// Whether it is the run's nominal point, which the Corner column names
    /// as Verify does.
    pub nominal: bool,
    /// Its value on each axis, in the order of [`PointTable::axes`].
    pub values: Vec<PointValue>,
    /// In a Monte Carlo run, the trials it runs there: "40 trials".
    pub trials: Option<String>,
}

/// One axis of the run set, as its column's head names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointAxis {
    pub name: String,
    /// Whether its values are numbers, which stand on the column's right.
    pub numeric: bool,
}

/// What each source of a Supply row that names several is set to, as a share
/// of the row's value: 1 for the first, which takes the value itself, or −1
/// where that one is negative. By row; a row whose sources' voltages are not
/// all numbers has none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SupplyShares(Vec<(String, Vec<(String, f64)>)>);

impl SupplyShares {
    pub fn of(rows: impl Iterator<Item = (String, Vec<(String, f64)>)>) -> Self {
        Self(rows.collect())
    }

    /// The sources of `dimension` with the share of each.
    #[must_use]
    pub fn sources(&self, dimension: &RunSetDimension) -> Option<&[(String, f64)]> {
        self.0
            .iter()
            .find(|(id, _)| *id == dimension.id)
            .map(|(_, sources)| sources.as_slice())
    }
}

/// The run set's points, over the axes they spread across.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointTable {
    pub axes: Vec<PointAxis>,
    pub rows: Vec<PointRow>,
    /// Each row's key, in row order, for a table that shows every row.
    keys: Vec<RowKey>,
    /// What every row says, folded into one number: a table whose words
    /// have not changed keeps the column widths measured for it.
    fingerprint: u64,
}

impl PointTable {
    /// Every point the run set resolves, in its own order, each value in
    /// its axis's own unit.
    #[must_use]
    pub fn of(state: &RunSetState) -> Self {
        Self::of_in(state, &RunSetDimension::unit, &SupplyShares::default())
    }

    /// Every point the run set resolves, each value in the unit `unit_of`
    /// gives its axis and a Supply row's under each source `supplies` knows
    /// the share of. In a Monte Carlo run, the points of the space, as a
    /// person chooses them, each saying the trials it runs there, never a
    /// row per trial.
    #[must_use]
    pub fn of_in(
        state: &RunSetState,
        unit_of: &dyn Fn(&RunSetDimension) -> Option<&'static str>,
        supplies: &SupplyShares,
    ) -> Self {
        let points = run_set::resolve_space(state).unwrap_or_default();
        let mut table = Self::from_points(&points, unit_of, supplies);
        if state.mode == run_set::RunMode::MonteCarlo {
            let trials = state.monte_carlo.trials;
            for (row, point) in table.rows.iter_mut().zip(&points) {
                row.trials = Some(if point.held_sample().is_some() {
                    "1 kept trial".to_owned()
                } else if trials == 1 {
                    "1 trial".to_owned()
                } else {
                    format!("{} trials", grouped_count(trials as usize))
                });
            }
            table.fingerprint = table.fold();
        }
        table
    }

    /// The table of points already resolved, each value in the unit
    /// `unit_of` gives its axis. A Supply row that sets several sources has a
    /// column for each one `supplies` knows the share of, so the table says
    /// what every source is set to.
    #[must_use]
    pub fn from_points(
        points: &[RunSetPoint<'_>],
        unit_of: &dyn Fn(&RunSetDimension) -> Option<&'static str>,
        supplies: &SupplyShares,
    ) -> Self {
        let axes: Vec<PointAxis> = points
            .first()
            .map(|point| {
                point
                    .coordinates
                    .iter()
                    .flat_map(|(dimension, _)| {
                        let axis = |name: &str| PointAxis {
                            name: name.to_owned(),
                            numeric: dimension.target.kind() != RunSetDimensionKind::ModelSection,
                        };
                        match supplies.sources(dimension) {
                            Some(sources) => sources.iter().map(|(name, _)| axis(name)).collect(),
                            None => vec![axis(&dimension.name)],
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rows: Vec<PointRow> = points
            .iter()
            .enumerate()
            .map(|(index, point)| PointRow {
                key: point.point_key(),
                number: index + 1,
                corner: corner_name(point),
                nominal: false,
                values: point
                    .coordinates
                    .iter()
                    .flat_map(|(dimension, value)| {
                        let unit = unit_of(dimension);
                        match supplies.sources(dimension) {
                            Some(sources) => sources
                                .iter()
                                .map(|(_, share)| PointValue::share(dimension, value, unit, *share))
                                .collect(),
                            None => vec![PointValue::of(dimension, value, unit)],
                        }
                    })
                    .collect(),
                trials: None,
            })
            .collect();
        let keys = rows
            .iter()
            .map(|row| RowKey::Text(row.key.clone()))
            .collect();
        let mut table = Self {
            axes,
            rows,
            keys,
            fingerprint: 0,
        };
        table.fingerprint = table.fold();
        table
    }

    /// The table with the sections the test reads shown, muted, where a model
    /// file's row is left to the test: `chosen` names them by row.
    #[must_use]
    pub fn with_test_sections(mut self, chosen: &[(String, String)]) -> Self {
        for (at, axis) in self.axes.iter().enumerate() {
            let Some((_, words)) = chosen.iter().find(|(row, _)| *row == axis.name) else {
                continue;
            };
            for value in self
                .rows
                .iter_mut()
                .filter_map(|row| row.values.get_mut(at))
            {
                if value.text.is_empty() {
                    value.unit = Some(words.clone());
                }
            }
        }
        self.fingerprint = self.fold();
        self
    }

    /// The table with the point `key` names, the run's nominal point, said
    /// to be it in the Corner column.
    #[must_use]
    pub fn with_nominal(mut self, key: Option<&str>) -> Self {
        for row in &mut self.rows {
            row.nominal = key == Some(row.key.as_str());
        }
        self.fingerprint = self.fold();
        self
    }

    /// What every row says, folded into one number.
    fn fold(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for axis in &self.axes {
            axis.name.hash(&mut hasher);
        }
        for row in &self.rows {
            row.key.hash(&mut hasher);
            row.corner.hash(&mut hasher);
            row.nominal.hash(&mut hasher);
            row.trials.hash(&mut hasher);
            for value in &row.values {
                value.text.hash(&mut hasher);
                value.unit.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// What every row says, folded into one number: it moves whenever a
    /// row, a value or an axis's name does.
    #[must_use]
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// The rows `query` picks, by position: a point whose corner's name or
    /// one of whose values holds the typed text, ignoring case ("125" picks
    /// the 125 °C points; a corner's name, that corner's). An empty query
    /// picks every row.
    #[must_use]
    pub fn matching(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return (0..self.rows.len()).collect();
        }
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.corner_words()
                    .is_some_and(|corner| corner.to_lowercase().contains(&query))
                    || row
                        .values
                        .iter()
                        .any(|value| value.shown().to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Whether the table has a Corner column: where the run set names corners,
    /// or a point is said to be the nominal one. Read off every row, not the
    /// rows shown, so a filter does not take it away.
    fn has_corners(&self) -> bool {
        self.rows.iter().any(|row| row.corner_words().is_some())
    }

    /// Whether the table says the trials each point runs: only in a Monte
    /// Carlo run.
    fn has_trials(&self) -> bool {
        self.rows.iter().any(|row| row.trials.is_some())
    }

    /// The table's columns, at the widths their words take: the Point
    /// column, which holds each row's box, the Corner column where a row has
    /// a name for it, then one per axis, each as wide as its words and the
    /// last taking the rest. A last axis of numbers keeps its width beside
    /// the others, and a blank column takes the rest, which in a Monte Carlo
    /// run says the trials each point runs. With `sortable`, a head click
    /// sorts by its column.
    fn columns(&self, ui: &Ui, sortable: bool) -> Vec<Column> {
        let widths = column_widths(ui, self);
        let sorts = |column: Column| {
            if sortable {
                column
            } else {
                column.unsortable()
            }
        };
        let mut columns = vec![sorts(Column::number("Point", widths[0]))];
        if self.has_corners() {
            columns.push(sorts(Column::words("Corner", widths[1])));
        }
        let first_axis = columns.len();
        let last = self.axes.len().checked_sub(1).filter(|_| !self.spare());
        for (index, axis) in self.axes.iter().enumerate() {
            // Each axis is as wide as its words; the last takes any width the
            // table has over the columns' own.
            let width = widths[index + first_axis];
            let column = sorts(if Some(index) == last {
                Column::name(axis.name.clone(), width)
            } else {
                Column::words(axis.name.clone(), width)
            });
            columns.push(if axis.numeric {
                column.align(ColumnAlign::Right)
            } else {
                column
            });
        }
        if self.spare() {
            let width = widths.get(first_axis + self.axes.len()).copied();
            columns.push(Column::name("", width.unwrap_or(0.0)).unsortable());
        }
        columns
    }

    /// Whether a blank column takes the table's spare width: where the last
    /// column holds numbers, which would otherwise stand at the far edge, or
    /// the table says the trials each point runs.
    fn spare(&self) -> bool {
        self.has_trials() || self.axes.last().is_none_or(|axis| axis.numeric)
    }
}

/// The unit each axis's values are read in: its own (degrees for a
/// temperature, volts for a supply), volts or amperes for a source, or, for a
/// row that sets a variable of the test, the unit of the variable's quantity.
pub fn axis_units(model: &Model) -> impl Fn(&RunSetDimension) -> Option<&'static str> + '_ {
    let variables = model.test_variables();
    move |dimension| {
        dimension.unit().or_else(|| {
            if let Some(source) = dimension.target.source() {
                return Some(source_unit(source)).filter(|unit| !unit.is_empty());
            }
            let name = dimension.target.variable()?;
            let variable = variables
                .iter()
                .find(|variable| variable.name.eq_ignore_ascii_case(name))?;
            quantity_unit(variable.quantity)
        })
    }
}

/// The unit a quantity is written in; none for a plain number.
const fn quantity_unit(quantity: DesignVariableQuantity) -> Option<&'static str> {
    match quantity {
        DesignVariableQuantity::Resistance => Some("\u{3a9}"),
        DesignVariableQuantity::Capacitance => Some("F"),
        DesignVariableQuantity::Voltage => Some("V"),
        DesignVariableQuantity::Current => Some("A"),
        DesignVariableQuantity::Temperature => Some("\u{b0}C"),
        DesignVariableQuantity::Dimensionless => None,
    }
}

/// The nominal point, as Verify names it.
const NOMINAL: &str = "Nominal";

impl PointRow {
    /// What the row's Corner cell says: its corner's name, or that it is
    /// the nominal point; nothing for another swept point.
    fn corner_words(&self) -> Option<&str> {
        self.corner
            .as_deref()
            .or_else(|| self.nominal.then_some(NOMINAL))
    }
}

/// The name of the corner that made a point; None for a swept combination.
fn corner_name(point: &RunSetPoint<'_>) -> Option<String> {
    point.corner.map(|corner| corner.name.clone())
}

/// One row's cells: its box and number, its corner where the table has that
/// column (empty for a swept point), its value on each axis, and the trials
/// it runs, muted, where the table says them.
fn row_cells(row: &PointRow, corners: bool, ticked: bool, refusal: Option<String>) -> Vec<Cell> {
    let number = u32::try_from(row.number).unwrap_or(u32::MAX);
    let mut cells = vec![
        Cell::number(row.number.to_string())
            .check(ticked)
            .check_refused(refusal.filter(|_| ticked))
            .sort_by(SortKey::Number(f64::from(number))),
    ];
    if corners {
        cells.push(row.corner_words().map_or_else(Cell::empty, Cell::text));
    }
    cells.extend(row.values.iter().map(PointValue::cell));
    if let Some(trials) = &row.trials {
        cells.push(Cell::runs(vec![TextRun::Muted(trials.clone())]));
    }
    cells
}

/// Each column's width: its widest words over every row, with the kit's
/// padding, whatever a filter shows. A box is as wide ticked as clear. Only
/// the distinct words of each column are measured, so ten thousand points
/// over a few values each measure a few cells, once for each table.
fn column_widths(ui: &Ui, table: &PointTable) -> Vec<f32> {
    let id = egui::Id::new("run-points.widths").with(table.fingerprint);
    if let Some(widths) = ui.data(|data| data.get_temp::<std::sync::Arc<Vec<f32>>>(id)) {
        return widths.as_ref().clone();
    }
    let corners = table.has_corners();
    let mut widths = Vec::with_capacity(table.axes.len() + 2);
    // The widest number is the last one.
    let last = table
        .rows
        .last()
        .map(|row| row_cells(row, false, false, None).swap_remove(0))
        .unwrap_or_else(|| Cell::number("").check(false));
    widths.push(fitted_standard_width(ui, "Point", [&last]));
    if corners {
        let names = table
            .rows
            .iter()
            .filter_map(PointRow::corner_words)
            .collect::<HashSet<_>>();
        let cells = names.into_iter().map(Cell::text).collect::<Vec<_>>();
        widths.push(fitted_standard_width(ui, "Corner", &cells));
    }
    for (index, axis) in table.axes.iter().enumerate() {
        let mut distinct: HashMap<(&str, Option<&str>), &PointValue> = HashMap::new();
        for row in &table.rows {
            if let Some(value) = row.values.get(index) {
                distinct
                    .entry((value.text.as_str(), value.unit.as_deref()))
                    .or_insert(value);
            }
        }
        let cells = distinct
            .values()
            .map(|value| value.cell())
            .collect::<Vec<_>>();
        widths.push(fitted_standard_width(ui, &axis.name, &cells));
    }
    if table.has_trials() {
        let notes = table
            .rows
            .iter()
            .filter_map(|row| row.trials.as_deref())
            .collect::<HashSet<_>>();
        let cells = notes
            .into_iter()
            .map(|note| Cell::runs(vec![TextRun::Muted(note.to_owned())]))
            .collect::<Vec<_>>();
        widths.push(fitted_standard_width(ui, "", &cells));
    }
    ui.data_mut(|data| data.insert_temp(id, std::sync::Arc::new(widths.clone())));
    widths
}

/// How wide the table stands with every column at its words' width: what a
/// panel that holds it is sized from.
pub fn table_width(ui: &Ui, table: &PointTable) -> f32 {
    column_widths(ui, table).iter().sum()
}

/// How a point table is drawn, beyond its rows.
pub struct PointTableView<'a> {
    /// The table's memory: its selection, sort and sideways scroll.
    pub state: &'a mut TableState,
    /// The tallest it may be before its rows scroll.
    pub max_height: f32,
    /// A head click sorts by its column.
    pub sortable: bool,
    /// Moves whenever a row's words or its box change, so a sorted table
    /// reads its rows again; `None` reads them again each frame it is
    /// sorted.
    pub revision: Option<u64>,
    /// Copy the selected rows this frame, as Ctrl+C does.
    pub copy: bool,
    /// Why a ticked box cannot be cleared, by its point's key: the box is
    /// greyed, saying why on hover.
    pub refusals: Option<&'a std::collections::HashMap<String, String>>,
}

/// What the reader did to a point table this frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointTableResponse {
    /// The points a box press, or Space, ticked (true) or cleared (false):
    /// every selected row's when the box is one of theirs, else its own.
    pub ticked: Option<(Vec<String>, bool)>,
    /// A row's menu was asked for: the row, by its place in the table, and
    /// where to draw the menu.
    pub menu: Option<(usize, egui::Pos2)>,
}

/// The table of the rows `shown`, by their place in `table`, each with a box
/// ticked while `ticked` holds its point. Every column is as wide as its
/// words; wider than that, the axes share what is over. Rows are selected as
/// in any table, Ctrl+A selecting every row shown, and a box pressed, or
/// Space, ticks or clears every selected row together, so one change chooses
/// a whole filtered set. No head holds a box. Only the rows in view are
/// laid out, so ten thousand points draw as quickly as forty.
pub fn point_table(
    ui: &mut Ui,
    id: &str,
    table: &PointTable,
    shown: &[usize],
    ticked: &dyn Fn(&str) -> bool,
    view: PointTableView<'_>,
) -> PointTableResponse {
    let corners = table.has_corners();
    let columns = table.columns(ui, view.sortable);
    let every = shown.len() == table.rows.len();
    let subset;
    let keys: &[RowKey] = if every {
        &table.keys
    } else {
        subset = shown
            .iter()
            .filter_map(|index| table.keys.get(*index).cloned())
            .collect::<Vec<_>>();
        &subset
    };
    let row_of = |index: usize| shown.get(index).and_then(|row| table.rows.get(*row));
    let mut drawn = DataTable::new(id, &columns, keys.len())
        .state(&mut *view.state)
        .keys(keys)
        .standard_rows()
        .multi_select()
        .copy_selection(view.copy)
        .max_height(view.max_height);
    if let Some(revision) = view.revision {
        drawn = drawn.revision(revision);
    }
    let spare = table.spare() && !table.has_trials();
    let response = drawn.show(ui, |index| {
        row_of(index).map_or_else(Vec::new, |row| {
            let refusal = view
                .refusals
                .and_then(|refusals| refusals.get(&row.key))
                .cloned();
            let mut cells = row_cells(row, corners, ticked(&row.key), refusal);
            if spare {
                cells.push(Cell::empty());
            }
            cells
        })
    });
    let mut answer = PointTableResponse::default();
    if let Some((index, on)) = response.checked {
        // Every selected row when the box is one of theirs, else its own.
        let reached = if view.state.is_selected(index) {
            view.state.selected_rows()
        } else {
            vec![index]
        };
        let keys = reached
            .into_iter()
            .filter_map(row_of)
            .map(|row| row.key.clone())
            .collect::<Vec<_>>();
        answer.ticked = Some((keys, on));
    }
    if let Some(request) = response.context_menu
        && let Some(&row) = shown.get(request.cell.row)
    {
        answer.menu = Some((row, request.position));
    }
    answer
}

/// The table of the rows `shown`, each with a box ticked while `ticked`
/// holds its point, `max_height` tall at most before it scrolls, as
/// [`point_table`] draws it. Changes `ticked`, which keeps the run set's
/// order. Whether it changed.
pub fn tick_table(
    ui: &mut Ui,
    id: &str,
    table: &PointTable,
    shown: &[usize],
    ticked: &mut Vec<String>,
    max_height: f32,
) -> bool {
    let state_id = egui::Id::new(id).with("state");
    let mut state = ui
        .data_mut(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let held = ticked.iter().map(String::as_str).collect::<HashSet<_>>();
    let response = point_table(
        ui,
        id,
        table,
        shown,
        &|key| held.contains(key),
        PointTableView {
            state: &mut state,
            max_height,
            sortable: false,
            revision: None,
            copy: false,
            refusals: None,
        },
    );
    ui.data_mut(|data| data.insert_temp(state_id, state));
    let Some((keys, on)) = response.ticked else {
        return false;
    };
    let reached = keys.iter().map(String::as_str).collect::<HashSet<_>>();
    let mut chosen = held;
    chosen.retain(|key| !reached.contains(key));
    if on {
        chosen.extend(&reached);
    }
    // In the run set's order, whatever order they were ticked in.
    let next = table
        .rows
        .iter()
        .filter(|row| chosen.contains(row.key.as_str()))
        .map(|row| row.key.clone())
        .collect::<Vec<_>>();
    if next == *ticked {
        return false;
    }
    *ticked = next;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetAction, dispatch};

    fn axis(state: &RunSetState, kind: RunSetDimensionKind) -> String {
        state
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == kind)
            .map(|dimension| dimension.id.clone())
            .expect("the run set declares the axis")
    }

    fn apply(state: &mut RunSetState, action: RunSetAction) {
        let transaction = dispatch(state, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    }

    /// A run set of 200 points: twenty temperatures from 30 °C to 125 °C
    /// against ten supplies from 0.9 V to 1.8 V.
    fn two_hundred_points() -> RunSetState {
        let mut state = RunSetState::default();
        for kind in [
            RunSetDimensionKind::Temperature,
            RunSetDimensionKind::Supply,
        ] {
            apply(&mut state, RunSetAction::AddDimension(kind));
        }
        if let Some(supply) = state
            .dimensions
            .iter_mut()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        {
            supply.target = AxisTarget::Supply {
                sources: vec!["VDD".to_owned()],
            };
        }
        let temperatures = (0..20)
            .map(|step| (30 + 5 * step).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let supplies = (0..10)
            .map(|step| format!("{:.1}", 0.9 + 0.1 * f64::from(step)))
            .collect::<Vec<_>>()
            .join("\n");
        let id = axis(&state, RunSetDimensionKind::Temperature);
        apply(
            &mut state,
            RunSetAction::SetValues {
                id,
                text: temperatures,
            },
        );
        let id = axis(&state, RunSetDimensionKind::Supply);
        apply(&mut state, RunSetAction::SetValues { id, text: supplies });
        state
    }

    /// Two hundred points are a table of two hundred rows, and a value
    /// typed in the filter picks the points at that value, on whichever
    /// axis it stands.
    #[test]
    fn a_value_typed_in_the_filter_picks_the_points_at_it_among_two_hundred() {
        let table = PointTable::of(&two_hundred_points());
        assert_eq!(table.rows.len(), 200);

        let hot = table.matching("125");
        assert_eq!(hot.len(), 10, "one 125 °C point per supply");
        assert!(
            hot.iter()
                .all(|index| table.rows[*index].values.iter().any(|v| v.text == "125")),
            "{hot:?}"
        );
        assert_eq!(
            table.matching("1.4").len(),
            20,
            "one 1.4 V point per temperature"
        );
        assert_eq!(table.matching("").len(), 200);
    }

    /// A value reads as it was written, its axis's unit apart from it, so
    /// the unit can stand back: a value written with the unit loses it from
    /// its words and keeps it as the unit.
    #[test]
    fn a_value_keeps_its_words_and_its_unit_apart() {
        let mut state = two_hundred_points();
        let id = axis(&state, RunSetDimensionKind::Supply);
        apply(
            &mut state,
            RunSetAction::SetValues {
                id,
                text: "1.0V".to_owned(),
            },
        );
        let table = PointTable::of(&state);
        let supply = &table.rows[0].values[1];
        assert_eq!(
            (supply.text.as_str(), supply.unit.as_deref(), supply.number),
            ("1.0", Some("V"), Some(1.0))
        );
        assert_eq!(supply.shown(), "1.0 V");
        assert_eq!(table.rows[0].values[0].shown(), "30 \u{b0}C");
    }

    /// A value a range made is written as the range is, with the decimals
    /// its start, stop and step take, and a prefix stands with the unit: the
    /// middle of 0.9 to 1.1 in steps of 0.1 reads 1.0 V, never 1000m V, and
    /// 900m reads 900 mV. A corner's own value keeps its own words.
    #[test]
    fn a_ranges_points_are_written_as_the_range_is_and_a_prefix_stands_with_the_unit() {
        let distinct = |table: &PointTable| {
            let mut seen = Vec::new();
            for row in &table.rows {
                let shown = row.values[1].shown();
                if !seen.contains(&shown) {
                    seen.push(shown);
                }
            }
            seen
        };
        let mut state = two_hundred_points();
        let supply = axis(&state, RunSetDimensionKind::Supply);
        apply(
            &mut state,
            RunSetAction::SetValues {
                id: supply.clone(),
                text: "0.9:1.1:0.1".to_owned(),
            },
        );
        assert_eq!(
            distinct(&PointTable::of(&state)),
            ["0.9 V", "1.0 V", "1.1 V"]
        );

        apply(
            &mut state,
            RunSetAction::AddCorner {
                name: "slow".to_owned(),
            },
        );
        let corner = state.corners[0].id.clone();
        apply(
            &mut state,
            RunSetAction::SetCornerValue {
                id: corner,
                dimension_id: supply.clone(),
                text: "0.95".to_owned(),
            },
        );
        assert_eq!(
            PointTable::of(&state).rows[0].values[1].shown(),
            "0.95 V",
            "the corner's value is its own, not rounded to the range's decimals"
        );

        apply(
            &mut state,
            RunSetAction::SetValues {
                id: supply,
                text: "900m, 1.1".to_owned(),
            },
        );
        let table = PointTable::of(&state);
        assert_eq!(distinct(&table)[1..], ["900 mV", "1.1 V"]);
        let swept = table
            .rows
            .iter()
            .find(|row| row.corner.is_none())
            .expect("a swept point");
        let value = &swept.values[1];
        assert_eq!(
            (value.text.as_str(), value.unit.as_deref()),
            ("900", Some("mV"))
        );
    }

    /// A point of a counted range or of one by the decade reads in
    /// significant digits, as many as tell it from the next one, and the
    /// filter picks it by them.
    #[test]
    fn the_points_of_a_counted_range_read_apart_however_small_or_close() {
        let mut state = two_hundred_points();
        let supply = axis(&state, RunSetDimensionKind::Supply);
        let mut table_of = |text: &str| {
            apply(
                &mut state,
                RunSetAction::SetValues {
                    id: supply.clone(),
                    text: text.to_owned(),
                },
            );
            PointTable::of(&state)
        };
        let of = |table: &PointTable, count: usize| {
            let mut shown = Vec::new();
            for row in &table.rows {
                let words = row.values[1].shown();
                if !shown.contains(&words) {
                    shown.push(words);
                }
            }
            assert_eq!(shown.len(), count, "{shown:?}");
            shown
        };

        let small = table_of("0.0001:0.001:n=4");
        assert_eq!(
            of(&small, 4),
            ["100 \u{b5}V", "400 \u{b5}V", "700 \u{b5}V", "1 mV"]
        );
        assert_eq!(small.matching("400 \u{b5}v").len(), small.rows.len() / 4);

        let decades = table_of("0.0001:0.01:2/dec");
        assert_eq!(
            of(&decades, 5),
            ["100 \u{b5}V", "316.2 \u{b5}V", "1 mV", "3.162 mV", "10 mV"]
        );

        let close = table_of("1:1.0001:n=5");
        assert_eq!(
            of(&close, 5),
            ["1 V", "1.000025 V", "1.00005 V", "1.000075 V", "1.0001 V"]
        );

        // Ends that read well as written keep their own prefix.
        let even = table_of("0.5:1.5:n=4");
        assert_eq!(of(&even, 4), ["0.5 V", "0.8333 V", "1.167 V", "1.5 V"]);
        let other = table_of("500m:1:n=3");
        assert_eq!(of(&other, 3), ["500 mV", "750 mV", "1 V"]);
    }

    /// The nominal point says so in the Corner column, as Verify names it,
    /// and typing that picks it.
    #[test]
    fn the_nominal_point_says_nominal_in_the_corner_column() {
        let mut state = two_hundred_points();
        apply(
            &mut state,
            RunSetAction::AddCorner {
                name: "slow_hot".to_owned(),
            },
        );
        let table = PointTable::of(&state);
        let swept: Vec<usize> = (0..table.rows.len())
            .filter(|&row| table.rows[row].corner.is_none())
            .collect();
        let nominal = table.rows[swept[0]].key.clone();
        let table = table.with_nominal(Some(&nominal));
        assert_eq!(table.rows[swept[0]].corner_words(), Some("Nominal"));
        assert_eq!(table.rows[swept[1]].corner_words(), None);
        assert_eq!(table.matching("nominal"), [swept[0]]);

        // A sweep with no corner says it too.
        let swept = PointTable::of(&two_hundred_points());
        assert!(!swept.has_corners());
        let nominal = swept.rows[1].key.clone();
        let swept = swept.with_nominal(Some(&nominal));
        assert!(swept.has_corners());
        assert_eq!(swept.matching("nominal"), [1]);
    }

    /// A named corner's points show its name, the swept points show none,
    /// and the name typed in the filter picks the corner's point.
    #[test]
    fn a_named_corners_points_show_its_name_and_the_filter_picks_them_by_it() {
        let mut state = two_hundred_points();
        apply(
            &mut state,
            RunSetAction::AddCorner {
                name: "slow_hot".to_owned(),
            },
        );
        let corner = state
            .corners
            .last()
            .expect("the corner was added")
            .id
            .clone();
        for (kind, text) in [
            (RunSetDimensionKind::Temperature, "125"),
            (RunSetDimensionKind::Supply, "0.9"),
        ] {
            let dimension_id = axis(&state, kind);
            apply(
                &mut state,
                RunSetAction::SetCornerValue {
                    id: corner.clone(),
                    dimension_id,
                    text: text.to_owned(),
                },
            );
        }

        let table = PointTable::of(&state);
        assert_eq!(table.rows[0].corner.as_deref(), Some("slow_hot"));
        assert!(
            table.rows[1..].iter().all(|row| row.corner.is_none()),
            "a swept point names no corner"
        );
        assert_eq!(table.matching("SLOW"), [0]);
    }
}
