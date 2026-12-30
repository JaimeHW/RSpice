//! Optimization convergence plots and exact retained candidate presentation.

use crate::presentation::{PlotView, stat_table, with_table_state};
use crate::printed::{PrintedTable, printed_table};
use crate::session::DrawnPlot;
use crate::strip::StripHeader;
use egui::Ui;
use rspice_results::optimization::{
    OptimizationConstraintObservation, OptimizationObjectiveGoal, OptimizationObjectiveObservation,
};
use rspice_results::result_presentation::{ResultIdentity, ResultPart};
use rspice_results::waveform::{HeldColumn, RetainedTrace};
use rspice_results::{analysis_result::AnalysisResult, optimization::history::OptimizationView};
use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::{self, Axis, PlotSpec, Trace, XScale, fmt_si_significant};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::table::{Align, Cell, Column, DataTable, SortKey, Tone};
use rspice_ui_kit::widgets::{Button, SegmentedWidth, segmented};
use std::collections::BTreeMap;

/// History and display inputs qualified for the host's active analysis.
pub struct OptimizationPlot<'a> {
    pub result: ResultIdentity,
    pub history: OptimizationView<'a>,
    pub selected: Option<usize>,
    pub plot_view: PlotView,
    pub cost_range: (f64, f64),
    /// Each design variable's least and greatest value, in the history's
    /// order.
    pub variable_ranges: &'a [(f64, f64)],
    /// Each design variable's unit, by its name in the history: `F`, `Ω`,
    /// and none for a variable without one.
    pub variable_units: &'a BTreeMap<String, &'a str>,
    /// Each goal's least and greatest measured value, in the history's
    /// order.
    pub goal_ranges: &'a [(f64, f64)],
    /// The reader's displayed significant digits.
    pub significant_digits: usize,
}

/// What the Table page lists of a run: its candidates, or the goals or the
/// constraints as the best of them met it.
pub struct OptimizationListing<'a> {
    pub result: ResultIdentity,
    pub history: OptimizationView<'a>,
    pub table: OptimizationTable,
    /// The candidate in hand.
    pub selected: Option<usize>,
    /// Each design variable's unit, by its name in the history.
    pub variable_units: &'a BTreeMap<String, &'a str>,
    /// The reader's displayed significant digits.
    pub significant_digits: usize,
}

/// Navigation and candidate requests to apply to the same bound source.
pub struct OptimizationResponse {
    pub view: plot::ViewChange,
    pub selected: Option<usize>,
    /// The cost strip as drawn, iteration then cost: the ranges the details
    /// panel states for the sheet, and the window the bar's zoom scales.
    pub drawn: Option<DrawnPlot>,
}

/// Exact metadata and index resolved by the host's candidate-selection gate.
pub struct CandidateView<'a> {
    pub analysis: &'a AnalysisResult<RetainedTrace>,
    pub index: usize,
    pub iterations: &'a [f64],
    pub best_cost: &'a f64,
    pub best_variables: &'a BTreeMap<String, f64>,
    /// Each design variable's unit, by its name in the history.
    pub variable_units: &'a BTreeMap<String, &'a str>,
    /// The reader's displayed significant digits.
    pub significant_digits: usize,
}

/// A value at the reader's digits, in its own unit: an SI prefix where the
/// unit takes one, and none on a decibel or a percentage, which `500 mdB`
/// would misstate. Full precision belongs to copy and export.
fn value_text(value: f64, unit: &str, digits: usize) -> String {
    fmt_si_significant(value, unit, digits)
}

/// `name`'s unit, or none when the host knows of none.
fn unit_of<'u>(units: &BTreeMap<String, &'u str>, name: &str) -> &'u str {
    units.get(name).copied().unwrap_or("")
}

/// What an objective asks of its measurement, in the reader's words.
fn goal_word(goal: OptimizationObjectiveGoal) -> &'static str {
    match goal {
        OptimizationObjectiveGoal::Minimize => "minimize",
        OptimizationObjectiveGoal::Maximize => "maximize",
        OptimizationObjectiveGoal::Target => "reach the target",
    }
}

/// A difference, signed so the direction reads at a glance, in the notation
/// every other value on the sheet uses.
fn signed_readout(delta: f64, unit: &str, digits: usize) -> String {
    let sign = if delta < 0.0 { "−" } else { "+" };
    format!("{sign}{}", value_text(delta.abs(), unit, digits))
}

/// An optimizer iteration: a count, never a measurement, so it prints whole
/// rather than as `3.000000000e0`.
fn iteration_text(iteration: f64, digits: usize) -> String {
    if iteration.fract() == 0.0 && iteration.abs() < 1e15 {
        format!("{}", iteration as i64)
    } else {
        value_text(iteration, "", digits)
    }
}

fn nearest_candidate_index(iterations: &[f64], requested: f64) -> Option<usize> {
    iterations
        .iter()
        .enumerate()
        .filter(|(_, value)| value.is_finite())
        .min_by(|(_, left), (_, right)| {
            (**left - requested)
                .abs()
                .total_cmp(&(**right - requested).abs())
        })
        .map(|(index, _)| index)
}

/// Which of the run's tables the Table page lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptimizationTable {
    /// Every evaluated candidate: its cost, its variables and what it
    /// measured.
    #[default]
    Candidates,
    /// Each goal as the best candidate met it.
    Goals,
    /// Each constraint as the best candidate held it.
    Constraints,
}

impl OptimizationTable {
    const ALL: [Self; 3] = [Self::Candidates, Self::Goals, Self::Constraints];

    const fn label(self) -> &'static str {
        match self {
            Self::Candidates => "Candidates",
            Self::Goals => "Goals",
            Self::Constraints => "Constraints",
        }
    }

    /// The tables the run holds rows for: goals and constraints only when
    /// the run states some.
    fn offered(view: &OptimizationView<'_>) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|table| match table {
                Self::Candidates => true,
                Self::Goals => !view.best_objectives.is_empty(),
                Self::Constraints => !view.best_constraints.is_empty(),
            })
            .collect()
    }

    /// Where this table, or the candidates where the run holds no such
    /// one, stands among those it holds.
    #[must_use]
    pub fn place(self, view: &OptimizationView<'_>) -> usize {
        let held = self.held(view);
        Self::offered(view)
            .iter()
            .position(|table| *table == held)
            .unwrap_or_default()
    }

    /// This table if the run holds it, else the candidates.
    fn held(self, view: &OptimizationView<'_>) -> Self {
        if Self::offered(view).contains(&self) {
            self
        } else {
            Self::Candidates
        }
    }
}

/// Offer the tables the run holds, where it holds more than its candidates,
/// and return the one the reader chose.
pub fn table_choice(
    ui: &mut Ui,
    view: &OptimizationView<'_>,
    table: OptimizationTable,
) -> Option<OptimizationTable> {
    let offered = OptimizationTable::offered(view);
    if offered.len() < 2 {
        return None;
    }
    let labels: Vec<&str> = offered.iter().map(|table| table.label()).collect();
    let mut index = offered
        .iter()
        .position(|candidate| *candidate == table.held(view))
        .unwrap_or_default();
    segmented(
        ui,
        "rspice.results.optimization.table",
        &labels,
        &mut index,
        SegmentedWidth::Natural,
    )
    .then(|| offered.get(index).copied())
    .flatten()
}

/// The sheet's bar: "Apply best to design", which writes the best candidate
/// into the plan's design variables. `apply` is what the button will write,
/// or why it cannot. True when the reader pressed it.
pub fn domain_bar(ui: &mut Ui, apply: Result<&str, &str>) -> bool {
    let (enabled, hover) = match apply {
        Ok(writes) => (true, writes),
        Err(reason) => (false, reason),
    };
    let response = Button::new("Apply best to design")
        .enabled(enabled)
        .show(ui);
    let response = if enabled {
        response.on_hover_text(hover)
    } else {
        response.on_disabled_hover_text(hover)
    };
    enabled && response.clicked()
}

/// The run's histories, one plot each over the iterations, across the whole
/// sheet: its candidates are listed on the Table page.
pub fn show(
    ui: &mut Ui,
    input: OptimizationPlot<'_>,
    cache: &mut plot::DecimationCache,
) -> OptimizationResponse {
    let OptimizationPlot {
        result,
        history: view,
        selected,
        plot_view,
        cost_range,
        variable_ranges,
        variable_units,
        goal_ranges,
        significant_digits: digits,
    } = input;
    let mut requested = None;
    // The histories show every candidate at once: a stored one is read
    // whole off the frame, and is shown once it has arrived.
    let held = |values: &rspice_results::waveform::WaveformValues| {
        values.fetch_whole().ready().unwrap_or_default()
    };
    let cost = held(&view.cost.y);
    let best_index = view.best_index;

    let plot_area = ui.available_rect_before_wrap();

    // The cost, every design variable and every goal, one strip each over
    // the shared iteration axis, so a step in a variable reads against the
    // cost it bought and the measurement it moved.
    let variables = view
        .variables
        .iter()
        .map(|(name, waveform)| (*name, held(&waveform.y)))
        .collect::<Vec<_>>();
    let goals = view
        .goals
        .iter()
        .map(|(name, waveform)| {
            (
                *name,
                held(&waveform.y),
                waveform.unit.as_deref().unwrap_or(""),
            )
        })
        .collect::<Vec<_>>();
    let unfitted = || std::iter::repeat((0.0, 1.0));
    let histories = std::iter::once(("cost", &cost[..], cost_range, "", Role::Cost))
        .chain(
            variables
                .iter()
                .zip(variable_ranges.iter().copied().chain(unfitted()))
                .map(|((name, values), range)| {
                    (
                        *name,
                        &values[..],
                        range,
                        unit_of(variable_units, name),
                        Role::Variable,
                    )
                }),
        )
        .chain(
            goals
                .iter()
                .zip(goal_ranges.iter().copied().chain(unfitted()))
                .map(|((name, values, unit), range)| {
                    (*name, &values[..], range, *unit, Role::Goal)
                }),
        )
        .collect::<Vec<_>>();
    let auto_x0 = view.iterations[0];
    let auto_x1 = *view.iterations.last().unwrap_or(&auto_x0);
    let x_pad = if auto_x0 < auto_x1 {
        (auto_x1 - auto_x0) * 0.025
    } else {
        auto_x0.abs().mul_add(0.025, 1.0)
    };
    let fitted_x = (auto_x0 - x_pad, auto_x1 + x_pad);
    let (x0, x1) = plot_view.x.unwrap_or(fitted_x);
    // The strips share one iteration axis, written once under the last of
    // them, as a Waves stack writes time once under its strips.
    let count = histories.len();
    let strip_height = (plot_area.height() - plot::X_AXIS_ROW_HEIGHT).max(0.0) / count as f32;
    let tokens = Tokens::get(ui.ctx());
    let strips = histories
        .iter()
        .enumerate()
        .map(|(index, &(name, values, range, unit, role))| HistoryStrip {
            name,
            unit,
            role,
            iterations: view.iterations,
            values,
            x: (x0, x1),
            x_bounds: fitted_x,
            y: if index == 0 {
                plot_view.y.unwrap_or_else(|| plot::padded_fit(range))
            } else {
                plot::padded_fit(range)
            },
            best_index,
            selected,
            color: tokens.color.traces[index % tokens.color.traces.len()],
            line: result.part(("history", index)),
            dots: result.part(("candidates", index)),
            digits,
        })
        .collect::<Vec<_>>();
    // One gutter for every strip, the widest any of them needs, so their
    // iteration grids stand one above another.
    let gutter = strips
        .iter()
        .map(|strip| strip.gutter(ui))
        .fold(plot::PLOT_GUTTER, f32::max);
    let mut view_change = plot::ViewChange::default();
    let mut drawn = None;
    for (index, strip) in strips.iter().enumerate() {
        let last = index + 1 == count;
        let top = strip_height.mul_add(index as f32, plot_area.top());
        let rect = egui::Rect::from_min_max(
            egui::pos2(plot_area.left(), top),
            egui::pos2(
                plot_area.right(),
                if last {
                    plot_area.bottom()
                } else {
                    top + strip_height
                },
            ),
        );
        let mut strip_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("rspice.results.optimization-history", index))
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        // Each strip names its quantity and that quantity's value at the best
        // candidate; the first one's header carries the sheet's Maximize.
        let best = strip.values.get(best_index).copied().unwrap_or(f64::NAN);
        StripHeader::new(
            strip.name,
            &format!(
                "{} · best {}",
                strip.role.words(),
                value_text(best, strip.unit, digits)
            ),
            &[],
        )
        .maximizable(index == 0)
        .show(&mut strip_ui);
        let response = history_strip(&mut strip_ui, strip, gutter, last, cache);
        if index == 0 {
            drawn = Some(DrawnPlot::of(&response));
        }
        if let Some(index) = response
            .clicked_x
            .and_then(|iteration| nearest_candidate_index(view.iterations, iteration))
        {
            requested = Some(index);
        }
        if !view_change.any() && response.view.any() {
            // Only the cost strip's value axis is the reader's to set; the
            // variables' strips each fit their own.
            view_change = plot::ViewChange {
                y: if index == 0 { response.view.y } else { None },
                ..response.view
            };
        }
    }

    ui.advance_cursor_after_rect(plot_area);
    OptimizationResponse {
        view: view_change,
        selected: requested,
        drawn,
    }
}

/// What a history is a history of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Cost,
    Variable,
    Goal,
}

impl Role {
    /// What a strip's header says its quantity is. The cost is no distance
    /// from the goals: a measurement to minimize or maximize adds its own
    /// value, so the cost has no best value to name and may be below zero.
    const fn words(self) -> &'static str {
        match self {
            Self::Cost => "weighted sum of the goals, lower is better",
            Self::Variable => "design variable",
            Self::Goal => "goal",
        }
    }
}

/// One history's strip: its values at each iteration, the best candidate
/// marked, and the selected one when it is another.
struct HistoryStrip<'a> {
    name: &'a str,
    /// The history's unit, none for the cost or a bare variable.
    unit: &'a str,
    role: Role,
    iterations: &'a [f64],
    values: &'a [f64],
    x: (f64, f64),
    /// The iterations the strip shows fitted, where a pan or a zoom out
    /// stops.
    x_bounds: (f64, f64),
    y: (f64, f64),
    best_index: usize,
    selected: Option<usize>,
    color: egui::Color32,
    /// The history's curve, and its candidates' dots.
    line: ResultPart,
    dots: ResultPart,
    digits: usize,
}

impl HistoryStrip<'_> {
    fn accessible_name(&self) -> String {
        format!("Optimization history of {}", self.name)
    }

    /// The left gutter this strip's value labels need.
    fn gutter(&self, ui: &Ui) -> f32 {
        let name = self.accessible_name();
        let spec = history_spec(ui, self, &name);
        plot::plot_rect(ui, &spec).left() - ui.available_rect_before_wrap().left()
    }

    fn value_at(&self, index: usize) -> f64 {
        self.values.get(index).copied().unwrap_or(f64::NAN)
    }
}

/// The strip's plot: its history as a line through a dot at each candidate,
/// the best candidate marked, and the selected one when it is another.
fn history_spec<'s>(ui: &Ui, strip: &HistoryStrip<'s>, accessible_name: &'s str) -> PlotSpec<'s> {
    let digits = strip.digits;
    let mut spec = PlotSpec::new(
        Axis::counting(strip.x.0, strip.x.1, "", 7).with_label("iteration"),
        XScale::Linear,
        Axis::linear_with(strip.y.0, strip.y.1, strip.unit, 5).with_label(strip.name),
    )
    .accessible_name(accessible_name)
    .accessible_detail("Exact value at each evaluated candidate.")
    // An axis without a unit is headed by its quantity's name.
    .with_y_without_unit(strip.name)
    .with_x_bounds(strip.x_bounds);
    if strip.values.len() == strip.iterations.len() {
        spec.traces
            .push(Trace::new(strip.iterations, strip.values, strip.color).cache_key(strip.line));
        // Each candidate is a dot where it was evaluated.
        spec.traces.push(
            Trace::new(strip.iterations, strip.values, strip.color)
                .draw(plot::DrawMode::Points)
                .width(4.0)
                .cache_key(strip.dots),
        );
    }
    if let Some(&best) = strip.iterations.get(strip.best_index) {
        spec.markers.push(plot::Marker {
            x: best,
            y: strip.value_at(strip.best_index),
            // The best candidate is a fact, not a success: primary ink.
            color: Tokens::get(ui.ctx()).color.text,
            label: format!(
                "best {}",
                value_text(strip.value_at(strip.best_index), strip.unit, digits)
            ),
            drop_line: true,
            label_dy: 0.0,
            shape: plot::MarkerShape::Point,
        });
    }
    if let Some(selection) = strip.selected
        && selection != strip.best_index
        && let Some(&iteration) = strip.iterations.get(selection)
    {
        spec.markers.push(plot::Marker {
            x: iteration,
            y: strip.value_at(selection),
            color: Tokens::get(ui.ctx()).color.accent,
            label: format!(
                "selected {}",
                value_text(strip.value_at(selection), strip.unit, digits)
            ),
            drop_line: true,
            label_dy: 0.0,
            shape: plot::MarkerShape::Point,
        });
    }
    spec
}

/// Draw `strip` on `gutter`, with the iteration row under it when `x_row`.
fn history_strip(
    ui: &mut Ui,
    strip: &HistoryStrip<'_>,
    gutter: f32,
    x_row: bool,
    cache: &mut plot::DecimationCache,
) -> plot::PlotResponse {
    let digits = strip.digits;
    let accessible_name = strip.accessible_name();
    let mut spec = history_spec(ui, strip, &accessible_name);
    spec.left_margin = gutter;
    if !x_row {
        spec = spec.without_x_axis_chrome();
    }
    let best_value = strip.value_at(strip.best_index);
    let readout = |iteration: f64| {
        nearest_candidate_index(strip.iterations, iteration).map_or_else(Vec::new, |index| {
            vec![
                (
                    "iteration".to_owned(),
                    iteration_text(strip.iterations[index], digits),
                ),
                (
                    strip.name.to_owned(),
                    value_text(strip.value_at(index), strip.unit, digits),
                ),
                (
                    "Δ best".to_owned(),
                    signed_readout(strip.value_at(index) - best_value, strip.unit, digits),
                ),
            ]
        })
    };
    plot::show(ui, &spec, cache, None, Some(&readout))
}

/// The histories of a run's candidates, read whole: the cost, each design
/// variable and each goal's measured value, with its unit.
struct CandidateHistories<'v> {
    cost: HeldColumn,
    variables: Vec<(&'v str, HeldColumn)>,
    goals: Vec<(&'v str, HeldColumn, &'v str)>,
}

impl<'v> CandidateHistories<'v> {
    /// `view`'s histories, each read whole by `read`; `None` where one
    /// cannot be read yet.
    fn of(
        view: &OptimizationView<'v>,
        read: impl Fn(&rspice_results::waveform::WaveformValues) -> Option<HeldColumn>,
    ) -> Option<Self> {
        Some(Self {
            cost: read(&view.cost.y)?,
            variables: view
                .variables
                .iter()
                .map(|(name, waveform)| Some((*name, read(&waveform.y)?)))
                .collect::<Option<_>>()?,
            goals: view
                .goals
                .iter()
                .map(|(name, waveform)| {
                    let unit = waveform.unit.as_deref().unwrap_or("");
                    Some((*name, read(&waveform.y)?, unit))
                })
                .collect::<Option<_>>()?,
        })
    }
}

/// List what the Table page shows of a run, and return the candidate the
/// reader picked.
pub fn show_table(ui: &mut Ui, input: OptimizationListing<'_>) -> Option<usize> {
    let OptimizationListing {
        result,
        history: view,
        table,
        selected,
        variable_units: units,
        significant_digits: digits,
    } = input;
    match table.held(&view) {
        OptimizationTable::Candidates => {
            // A stored history is read off the frame, and its cells are
            // blank until it has arrived.
            let histories = CandidateHistories::of(&view, |values| {
                Some(values.fetch_whole().ready().unwrap_or_default())
            })?;
            candidates_table(
                ui,
                &CandidateRows {
                    view: &view,
                    histories: &histories,
                    units,
                    selected,
                    result,
                    digits,
                },
            )
        }
        OptimizationTable::Goals => {
            goals_table(ui, &view, digits, result);
            None
        }
        OptimizationTable::Constraints => {
            constraints_table(ui, &view, digits, result);
            None
        }
    }
}

/// What the candidates' table reads.
struct CandidateRows<'a, 'v> {
    view: &'a OptimizationView<'v>,
    histories: &'a CandidateHistories<'v>,
    /// Each variable's unit, by name.
    units: &'a BTreeMap<String, &'a str>,
    selected: Option<usize>,
    result: ResultIdentity,
    digits: usize,
}

/// The sheet's tables in its words, for a printed page: every candidate, and
/// each goal and constraint as the best one met it. `None` while the history
/// is still being read.
pub fn printed(
    view: &OptimizationView<'_>,
    units: &BTreeMap<String, &str>,
    digits: usize,
) -> Option<Vec<(String, PrintedTable)>> {
    let histories = CandidateHistories::of(view, |values| values.fetch_whole().ready())?;
    let tables = OptimizationTable::offered(view).into_iter().map(|table| {
        let printed = match table {
            OptimizationTable::Candidates => printed_table(
                candidate_heads(&histories),
                (0..view.iterations.len())
                    .map(|index| candidate_cells(view, &histories, units, digits, index)),
            ),
            OptimizationTable::Goals => printed_table(
                GOAL_HEADS.map(|(head, ..)| head),
                view.best_objectives
                    .iter()
                    .map(|observation| goal_cells(observation, digits)),
            ),
            OptimizationTable::Constraints => printed_table(
                CONSTRAINT_HEADS.map(|(head, ..)| head),
                view.best_constraints
                    .iter()
                    .map(|observation| constraint_cells(observation, digits)),
            ),
        };
        (table.label().to_owned(), printed)
    });
    Some(tables.collect())
}

/// The candidates' heads: the iteration, the cost, its distance from the
/// best, each design variable and what each goal measured.
fn candidate_heads<'n>(histories: &CandidateHistories<'n>) -> Vec<&'n str> {
    let mut heads = vec!["Iteration", "Cost", "\u{0394} from best"];
    heads.extend(histories.variables.iter().map(|(name, _)| *name));
    heads.extend(histories.goals.iter().map(|(name, ..)| *name));
    heads.push("Disposition");
    heads
}

/// The cells of the candidate at `index`.
fn candidate_cells(
    view: &OptimizationView<'_>,
    histories: &CandidateHistories<'_>,
    units: &BTreeMap<String, &str>,
    digits: usize,
    index: usize,
) -> Vec<Cell> {
    let iteration = view.iterations[index];
    let at = |values: &HeldColumn| values.get(index).copied().unwrap_or(f64::NAN);
    let cost = at(&histories.cost);
    let mut cells = vec![
        Cell::number(iteration_text(iteration, digits)).sort_by(SortKey::Number(iteration)),
        Cell::number(value_text(cost, "", digits)).sort_by(SortKey::Number(cost)),
        Cell::number(signed_readout(cost - view.best_cost, "", digits))
            .sort_by(SortKey::Number(cost - view.best_cost)),
    ];
    let variables = histories.variables.iter();
    let variables = variables.map(|(name, values)| (at(values), unit_of(units, name)));
    let goals = histories.goals.iter();
    let goals = goals.map(|(_, values, unit)| (at(values), *unit));
    cells.extend(variables.chain(goals).map(|(value, unit)| {
        Cell::number(value_text(value, unit, digits)).sort_by(SortKey::Number(value))
    }));
    let last = index + 1 == view.iterations.len();
    cells.push(if view.best_index == index {
        disposition(
            if last && view.converged {
                "best · converged"
            } else {
                "best"
            },
            true,
        )
    } else if last {
        disposition(
            if view.converged {
                "converged"
            } else {
                "stopped"
            },
            view.converged,
        )
    } else {
        Cell::text("Evaluated")
    });
    cells
}

/// Every evaluated candidate: a column for the iteration, the cost and its
/// distance from the best, then one per design variable and per goal.
/// Returns the row the reader picked.
fn candidates_table(ui: &mut Ui, rows: &CandidateRows<'_, '_>) -> Option<usize> {
    let CandidateRows {
        view,
        histories,
        units,
        selected,
        result,
        digits,
    } = *rows;
    let heads = candidate_heads(histories);
    let last = heads.len() - 1;
    let columns: Vec<Column> = heads
        .into_iter()
        .enumerate()
        .map(|(column, head)| {
            if column == last {
                Column::name(head, 96.0)
            } else {
                Column::name(head, if column == 0 { 64.0 } else { 72.0 }).align(Align::Right)
            }
        })
        .collect();
    let candidates = view.iterations.len();
    let revision = result.part(("candidates-table", digits));
    let mut requested = None;
    with_table_state(ui, "optimization", |ui, state| {
        if state.selected_row() != selected {
            match selected {
                Some(index) => state.select(index, None),
                None => state.selection = None,
            }
        }
        let response = DataTable::new("rspice.results.optimization", &columns, candidates)
            .state(state)
            .freeze(1)
            .revision(revision)
            .max_height(ui.available_height())
            .show(ui, |index| {
                candidate_cells(view, histories, units, digits, index)
            });
        if response.clicked.is_some() || response.selection_changed {
            requested = state.selected_row();
        }
    });
    requested
}

/// The goals' heads: each with its width and whether its cells are figures.
const GOAL_HEADS: [(&str, f32, bool); 7] = [
    ("Measurement", 96.0, false),
    ("Goal", 80.0, false),
    ("Value", 72.0, true),
    ("Target", 72.0, true),
    ("Scale", 64.0, true),
    ("Weight", 56.0, true),
    ("Cost", 64.0, true),
];

/// The constraints' heads: each with its width and whether its cells are
/// figures.
const CONSTRAINT_HEADS: [(&str, f32, bool); 7] = [
    ("Measurement", 96.0, false),
    ("Value", 72.0, true),
    ("Lower", 72.0, true),
    ("Upper", 72.0, true),
    ("Tolerance", 64.0, true),
    ("Scale", 64.0, true),
    ("Violation", 64.0, true),
];

/// The columns of a table with these heads.
fn columns_of(heads: &[(&str, f32, bool)]) -> Vec<Column> {
    heads
        .iter()
        .map(|&(head, width, figure)| {
            let column = Column::name(head, width);
            if figure {
                column.align(Align::Right)
            } else {
                column
            }
        })
        .collect()
}

/// The cells of one goal's row.
fn goal_cells(observation: &OptimizationObjectiveObservation, digits: usize) -> Vec<Cell> {
    let term = &observation.objective;
    vec![
        Cell::text(term.measurement.clone()),
        Cell::text(goal_word(term.goal)),
        Cell::number(value_text(observation.value, &term.unit, digits))
            .sort_by(SortKey::Number(observation.value)),
        term.target.map_or_else(Cell::absent, |target| {
            Cell::number(value_text(target, &term.unit, digits)).sort_by(SortKey::Number(target))
        }),
        Cell::number(value_text(term.scale, &term.unit, digits))
            .sort_by(SortKey::Number(term.scale)),
        Cell::number(value_text(term.weight, "", digits)).sort_by(SortKey::Number(term.weight)),
        Cell::number(value_text(observation.contribution, "", digits))
            .sort_by(SortKey::Number(observation.contribution)),
    ]
}

/// The cells of one constraint's row.
fn constraint_cells(observation: &OptimizationConstraintObservation, digits: usize) -> Vec<Cell> {
    let term = &observation.constraint;
    let bound = |value: Option<f64>| {
        value.map_or_else(Cell::absent, |value| {
            Cell::number(value_text(value, &term.unit, digits)).sort_by(SortKey::Number(value))
        })
    };
    let violation = Cell::number(value_text(observation.violation, "", digits))
        .sort_by(SortKey::Number(observation.violation));
    vec![
        Cell::text(term.measurement.clone()),
        Cell::number(value_text(observation.value, &term.unit, digits))
            .sort_by(SortKey::Number(observation.value)),
        bound(term.lower),
        bound(term.upper),
        Cell::number(value_text(term.tolerance, &term.unit, digits))
            .sort_by(SortKey::Number(term.tolerance)),
        Cell::number(value_text(term.scale, &term.unit, digits))
            .sort_by(SortKey::Number(term.scale)),
        if observation.violation > 0.0 {
            violation.toned(Tone::Caution)
        } else {
            violation
        },
    ]
}

/// Each goal as the best candidate met it: what it measures, what it asks,
/// the value reached and what that cost.
fn goals_table(ui: &mut Ui, view: &OptimizationView<'_>, digits: usize, result: ResultIdentity) {
    let columns = columns_of(&GOAL_HEADS);
    let goals = view.best_objectives;
    let revision = result.part(("goals-table", digits));
    with_table_state(ui, "optimization-goals", |ui, state| {
        DataTable::new("rspice.results.optimization-goals", &columns, goals.len())
            .state(state)
            .freeze(1)
            .revision(revision)
            .max_height(ui.available_height())
            .show(ui, |index| goal_cells(&goals[index], digits));
    });
}

/// Each constraint as the best candidate held it: its limits, the value
/// reached and by how much it broke them.
fn constraints_table(
    ui: &mut Ui,
    view: &OptimizationView<'_>,
    digits: usize,
    result: ResultIdentity,
) {
    let columns = columns_of(&CONSTRAINT_HEADS);
    let constraints = view.best_constraints;
    let revision = result.part(("constraints-table", digits));
    with_table_state(ui, "optimization-constraints", |ui, state| {
        DataTable::new(
            "rspice.results.optimization-constraints",
            &columns,
            constraints.len(),
        )
        .state(state)
        .freeze(1)
        .revision(revision)
        .max_height(ui.available_height())
        .show(ui, |index| constraint_cells(&constraints[index], digits));
    });
}

/// What the run as a whole did, for the details panel: how many candidates
/// it tried, how it ended and its best.
pub fn run_facts(ui: &mut Ui, view: &OptimizationView<'_>, digits: usize) {
    section_header(ui, "Optimization", None);
    let best = view
        .iterations
        .get(view.best_index)
        .copied()
        .unwrap_or(f64::NAN);
    stat_table(
        ui,
        &[
            ("Iterations", view.iterations.len().to_string(), true),
            (
                "Outcome",
                if view.converged {
                    "Converged"
                } else {
                    "Stopped"
                }
                .to_owned(),
                false,
            ),
            ("Best cost", value_text(view.best_cost, "", digits), true),
            ("Best iteration", iteration_text(best, digits), true),
        ],
    );
}

pub fn right_panel(ui: &mut Ui, input: CandidateView<'_>) {
    let CandidateView {
        analysis,
        index,
        iterations,
        best_cost,
        best_variables,
        variable_units,
        significant_digits: digits,
    } = input;
    let cost = analysis
        .waveforms
        .iter()
        .find(|waveform| waveform.name == "OPT_COST")
        .and_then(|waveform| waveform.y.sample(index));

    section_header(ui, "Selected optimization candidate", None);
    // The iteration is an index, not a measurement: it printed as
    // "3.00000000000000000e0".
    let mut rows = vec![
        ("Iteration", iteration_text(iterations[index], digits), true),
        (
            "Cost",
            cost.map_or_else(
                || "unavailable".to_owned(),
                |value| value_text(value, "", digits),
            ),
            true,
        ),
        (
            "Cost from best",
            cost.map_or_else(
                || "unavailable".to_owned(),
                |value| signed_readout(value - *best_cost, "", digits),
            ),
            true,
        ),
    ];
    let mut variables: Vec<_> = analysis
        .waveforms
        .iter()
        .filter_map(|waveform| {
            let name = waveform.name.strip_prefix("OPT_")?;
            (name != "COST").then(|| (name, waveform.y.sample(index)))
        })
        .collect();
    variables.sort_by(|left, right| left.0.cmp(right.0));
    rows.extend(variables.into_iter().map(|(name, value)| {
        let unit = unit_of(variable_units, name);
        let value = value.map_or_else(
            || "unavailable".to_owned(),
            |value| {
                best_variables.get(name).map_or_else(
                    || value_text(value, unit, digits),
                    |best| {
                        format!(
                            "{} · Δ {}",
                            value_text(value, unit, digits),
                            signed_readout(value - *best, unit, digits)
                        )
                    },
                )
            },
        );
        (name, value, false)
    }));
    // The run converged or stopped once, not once per candidate; the run's
    // own facts state it.
    rows.push((
        "Best candidate",
        if candidate_matches_best(analysis, index, *best_cost, best_variables) {
            "yes"
        } else {
            "no"
        }
        .to_owned(),
        false,
    ));
    stat_table(ui, &rows);
}

fn candidate_matches_best(
    analysis: &AnalysisResult<RetainedTrace>,
    index: usize,
    best_cost: f64,
    best_variables: &BTreeMap<String, f64>,
) -> bool {
    let cost_matches = analysis
        .waveforms
        .iter()
        .find(|waveform| waveform.name == "OPT_COST")
        .and_then(|waveform| waveform.y.sample(index))
        .is_some_and(|cost| cost.to_bits() == best_cost.to_bits());
    cost_matches
        && best_variables.iter().all(|(name, best)| {
            analysis
                .waveforms
                .iter()
                .find(|waveform| waveform.name.strip_prefix("OPT_") == Some(name.as_str()))
                .and_then(|waveform| waveform.y.sample(index))
                .is_some_and(|value| value.to_bits() == best.to_bits())
        })
}

/// The outcome cell, in sentence case. A run that stopped short of
/// convergence is the one verdict here and keeps the warning tone; the best
/// candidate and a converged run are facts and read as plain text.
fn disposition(label: &str, converged: bool) -> Cell {
    let mut chars = label.chars();
    let text = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect::<String>()
    });
    Cell::text(text).toned(if converged {
        Tone::Neutral
    } else {
        Tone::Caution
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A goal prints in the sheet's words, and one without a unit names none.
    #[test]
    fn a_printed_goal_reads_as_its_sheet() {
        use rspice_results::optimization::OptimizationObjectiveTerm;
        let cost =
            rspice_results::waveform::RetainedWaveform::new("OPT_COST", vec![0.0], vec![2.5e-3]);
        let goal = |measurement: &str, unit: &str, goal, target| OptimizationObjectiveObservation {
            objective: OptimizationObjectiveTerm {
                measurement: measurement.to_owned(),
                unit: unit.to_owned(),
                goal,
                target,
                scale: 1.0,
                weight: 2.0,
            },
            value: 1.5e-3,
            contribution: 2.5e-3,
        };
        let goals = [
            goal("offset", "V", OptimizationObjectiveGoal::Minimize, None),
            goal("ratio", "", OptimizationObjectiveGoal::Target, Some(1.0)),
        ];
        let view = OptimizationView {
            iterations: &[0.0],
            cost: &cost,
            variables: Vec::new(),
            goals: Vec::new(),
            best_cost: 2.5e-3,
            best_objectives: &goals,
            best_constraints: &[],
            best_index: 0,
            converged: true,
        };
        let tables = printed(&view, &BTreeMap::new(), 4).expect("the history is in memory");
        let titles: Vec<&str> = tables.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(titles, ["Candidates", "Goals"]);
        let rows = &tables[1].1.1;
        assert_eq!(rows[0][..4], ["offset", "minimize", "1.5 mV", "\u{2014}"]);
        assert_eq!(rows[1][..4], ["ratio", "reach the target", "0.0015", "1"]);
        assert_eq!(
            tables[0].1.1[0].last().map(String::as_str),
            Some("Best \u{b7} converged")
        );
    }

    #[test]
    fn convergence_selection_snaps_to_exact_candidate() {
        let iterations = [0.0, 1.0, 3.0, 8.0];
        assert_eq!(nearest_candidate_index(&iterations, 2.4), Some(2));
        assert_eq!(nearest_candidate_index(&iterations, 7.9), Some(3));
    }

    #[test]
    fn convergence_selection_rejects_non_finite_history() {
        assert_eq!(nearest_candidate_index(&[f64::NAN], 1.0), None);
    }
}
