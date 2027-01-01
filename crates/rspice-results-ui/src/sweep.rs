//! The Sweep sheet: a measured value of every point of a sweep, corner run
//! or temperature step, drawn against a swept quantity.
//!
//! It is ADE's Plot Across Design Points and ADS's value-against-sweep plot:
//! one point per member, the swept quantity on X, the value on Y, and a
//! curve per value of every other swept quantity, told apart by colour,
//! then by dash. The X caption's menu swaps which swept quantity stands on
//! X, as ViVA's Swap Sweep Var does. The plot has the whole sheet; the
//! points it draws are listed on the Table tab, one row per point. The point
//! selected in that list has a ring round its dot on the plot.

use crate::presentation::{
    PlotView, table_row_menu, well_hint, well_hint_leading, with_table_state,
};
use crate::printed::{PrintedTable, printed_table};
use crate::quantity_field::{QuantityField, RowRefusal};
use crate::strip::{LegendChip, LegendGlyph, StripHeader};
use egui::Ui;
use rspice_results::display_preferences::CursorInterpolation;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnPane, DrawnStrip,
};
use rspice_results::number_format::typed::FieldUnit;
use rspice_results::result_presentation::{AnalysisPresentationKey, ResultIdentity};
use rspice_results::sweep_table::{OutputKind, SweepCurve, SweepOutput, SweepTable};
use rspice_ui_kit::plot::{self, Axis, PlotSpec, Trace, XScale, fmt_si_significant};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::table::{Align, Cell, Column, DataTable, SortKey};

/// What the sheet says when the shown analysis is no sweep.
pub const ABSENT_STATE: &str = "No sweep in this analysis — run a .STEP, corner or temperature sweep, \
     then pick one of its points in the data browser";

/// What the sheet says when no swept quantity is a number to stand on X, and
/// what it says to open instead.
const NO_NUMERIC_AXIS: &str = "No swept quantity here is a number to plot against.";
const OPEN_POINTS: &str = "Show the points in the table";

/// The reader's choices on the sheet, by name, never by position: a re-run
/// that measures one value fewer must not move the reader onto another.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SweepSheetState {
    /// The value drawn on Y: a `.MEAS` name, or a signal.
    pub output: Option<String>,
    /// The swept quantity on X.
    pub x: Option<String>,
    /// Where a signal is read on each member's own X axis; its record's end
    /// when `None`.
    pub at: Option<f64>,
    /// The point the reader selected.
    pub selected: Option<SelectedPoint>,
}

/// A selected point: its row in the table, and the analysis that holds it.
/// The analysis names its run, so a selection made on one run marks nothing
/// on another.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectedPoint {
    pub analysis: AnalysisPresentationKey,
    pub row: usize,
    /// The list of the points has yet to bring the row into view.
    pub reveal: bool,
}

/// What the reader did to the selected point this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PointSelection {
    #[default]
    Kept,
    /// The point in this row of the table.
    Chosen(usize),
    Cleared,
}

/// The value a sheet with nothing chosen draws: the first `.MEAS` result,
/// else the first voltage the run plots of itself, else the first voltage,
/// else whatever comes first. The current of a source is not what a sweep is
/// run for.
fn first_output(table: &SweepTable) -> Option<usize> {
    let first = |wanted: fn(&SweepOutput) -> bool| table.outputs.iter().position(wanted);
    first(|output| output.kind == OutputKind::Measurement)
        .or_else(|| first(|output| output.plotted && output.unit == "V"))
        .or_else(|| first(|output| output.unit == "V"))
        .or_else(|| first(|_| true))
}

/// The value and the quantity the sheet draws, as positions in the table:
/// the reader's choice where the table still has it, else the first value
/// worth opening on against the first numeric quantity.
#[must_use]
pub fn resolve(table: &SweepTable, state: &SweepSheetState) -> (Option<usize>, Option<usize>) {
    let output = state
        .output
        .as_deref()
        .and_then(|name| table.outputs.iter().position(|output| output.name == name))
        .or_else(|| first_output(table));
    let x = state
        .x
        .as_deref()
        .and_then(|name| {
            table
                .axes
                .iter()
                .position(|axis| axis.name == name && axis.is_numeric())
        })
        .or_else(|| table.axes.iter().position(|axis| axis.is_numeric()));
    (output, x)
}

/// What a value is called in a select and a column head: its name and,
/// for a signal read at a point, where.
fn output_head(table: &SweepTable, output: usize, at: Option<f64>) -> String {
    let Some(column) = table.outputs.get(output) else {
        return String::new();
    };
    match (column.kind, &table.signal_axis) {
        (OutputKind::Signal, Some((_, unit))) => match at {
            Some(at) => format!("{} at {}", column.name, fmt_si_significant(at, unit, 4)),
            None => format!("{} at end", column.name),
        },
        _ => column.name.clone(),
    }
}

/// Width of the value select: a `.MEAS` name or a signal's.
const OUTPUT_SELECT_WIDTH: f32 = 128.0;
/// Width of the quantity select.
const AXIS_SELECT_WIDTH: f32 = 88.0;
/// Width of the field a signal is read at: `100.0µ` and its unit.
const AT_FIELD_WIDTH: f32 = 72.0;

/// The sheet's controls in its bar: the value drawn, the quantity it is
/// drawn against, and where a signal is read. `false` when the shown
/// analysis is no sweep, so the bar states the sheet's purpose instead.
pub fn domain_bar(ui: &mut Ui, table: Option<&SweepTable>, state: &mut SweepSheetState) -> bool {
    let Some(table) = table else {
        return false;
    };
    let (output, x) = resolve(table, state);
    crate::chrome::bars::bar_label(ui, "Plot");
    let names: Vec<String> = table
        .outputs
        .iter()
        .map(|output| output.name.clone())
        .collect();
    let current = output.map_or("", |output| table.outputs[output].name.as_str());
    if let Some(picked) = rspice_ui_kit::widgets::select(
        ui,
        "rspice.results.sweep-output",
        "Value plotted",
        current,
        &names,
        OUTPUT_SELECT_WIDTH,
    ) {
        state.output = Some(names[picked].clone());
    }
    let numeric: Vec<String> = table.numeric_axes().map(|axis| axis.name.clone()).collect();
    if !numeric.is_empty() {
        ui.add_space(8.0);
        crate::chrome::bars::bar_label(ui, "against");
        let current = x.map_or("", |x| table.axes[x].name.as_str());
        if let Some(picked) = rspice_ui_kit::widgets::select(
            ui,
            "rspice.results.sweep-x",
            "Swept quantity on X",
            current,
            &numeric,
            AXIS_SELECT_WIDTH,
        ) {
            state.x = Some(numeric[picked].clone());
        }
    }
    read_at_field(ui, table, output, state);
    true
}

/// Where the drawn signal is read on each point's own X axis; nothing where
/// what is drawn is one value a point.
fn read_at_field(
    ui: &mut Ui,
    table: &SweepTable,
    output: Option<usize>,
    state: &mut SweepSheetState,
) {
    if let Some(output) = output
        && table.outputs[output].kind == OutputKind::Signal
        && let Some((quantity, unit)) = &table.signal_axis
    {
        ui.add_space(8.0);
        crate::chrome::bars::bar_label(ui, "at");
        let mut refused = RowRefusal::default();
        let output = QuantityField::new(
            egui::Id::new("rspice.results.sweep-at"),
            quantity,
            state.at,
            &FieldUnit::new(unit.as_str()),
            AT_FIELD_WIDTH,
        )
        .may_be_empty("end")
        .show(ui, |_| Ok(()));
        let field = output.response.clone();
        if let Some(at) = refused.note(output) {
            state.at = at;
        }
        field.on_hover_text(format!(
            "Where on each point's own {quantity} axis the signal is read; its end when empty"
        ));
        refused.on_bar(ui);
    }
}

/// Whether a list of the samples of the shown analysis is a list of the
/// points already: one analysis that holds one sample a point along the one
/// quantity it was swept over, and no value measured beside them.
#[must_use]
pub fn samples_are_the_points(table: &SweepTable) -> bool {
    table.signal_axis.is_none()
        && matches!(&table.axes[..], [axis] if axis.is_numeric())
        && table
            .outputs
            .iter()
            .all(|output| output.kind == OutputKind::Sample)
}

/// What the signal select offers when the points are listed without one.
const NO_SIGNAL: &str = "None";

/// The Table tab's controls over the points it lists: the signal read at
/// each beside the values it measured, and where that is read. They are the
/// sheet's own choices, so the plot draws what the table lists.
pub fn points_bar(ui: &mut Ui, table: &SweepTable, state: &mut SweepSheetState) {
    let (output, _) = resolve(table, state);
    let measured = table
        .outputs
        .iter()
        .any(|output| output.kind != OutputKind::Signal);
    let names: Vec<String> = measured
        .then(|| NO_SIGNAL.to_owned())
        .into_iter()
        .chain(
            table
                .outputs
                .iter()
                .filter(|output| output.kind == OutputKind::Signal)
                .map(|output| output.name.clone()),
        )
        .collect();
    if names.len() > usize::from(measured) {
        crate::chrome::bars::bar_label(ui, "Signal");
        let current = output
            .map(|output| &table.outputs[output])
            .filter(|output| output.kind == OutputKind::Signal)
            .map_or(NO_SIGNAL, |output| output.name.as_str());
        if let Some(picked) = rspice_ui_kit::widgets::select(
            ui,
            "rspice.results.sweep-points-signal",
            "Signal read at each point",
            current,
            &names,
            OUTPUT_SELECT_WIDTH,
        ) {
            state.output = (!measured || picked > 0).then(|| names[picked].clone());
        }
        read_at_field(ui, table, resolve(table, state).0, state);
    }
}

/// What the host resolved for the sheet to draw.
pub struct SweepView<'a> {
    pub table: &'a SweepTable,
    /// Each row's value of the drawn output, read where the reader asked.
    pub values: &'a [Option<f64>],
    pub state: &'a SweepSheetState,
    /// The row of the selected point, when this table holds it.
    pub selected: Option<usize>,
    pub plot_view: PlotView,
    pub result: ResultIdentity,
    /// The reader's displayed significant digits.
    pub significant_digits: usize,
    /// The analysis the sheet draws, as its strip header names it: `DCS`.
    pub kind_tag: &'a str,
}

impl<'a> SweepView<'a> {
    fn points(&self) -> SweepPoints<'a> {
        SweepPoints {
            table: self.table,
            values: self.values,
            state: self.state,
            significant_digits: self.significant_digits,
        }
    }
}

/// The points of a sweep as the sheet reads them.
#[derive(Clone, Copy)]
pub struct SweepPoints<'a> {
    pub table: &'a SweepTable,
    /// Each row's value of the drawn output, read where the reader asked.
    pub values: &'a [Option<f64>],
    pub state: &'a SweepSheetState,
    /// The reader's displayed significant digits.
    pub significant_digits: usize,
}

/// The points' table in its words, for a printed page: a row for each point.
pub fn printed(points: &SweepPoints<'_>) -> PrintedTable {
    let (output, _) = resolve(points.table, points.state);
    let rows = PointRows::of(points, output);
    printed_table(
        rows.heads(),
        (0..points.table.rows.len()).map(|row| rows.cells(row)),
    )
}

/// The sheet's plot for a printed page: its curves in the inks of `traces`,
/// each with a dot at every point measured, over the window `plot_view` shows.
/// `None` where the sheet draws no plot.
pub fn drawn_strip(
    points: &SweepPoints<'_>,
    plot_view: PlotView,
    analysis_id: u64,
    traces: &[egui::Color32],
) -> Option<DrawnStrip> {
    let table = points.table;
    let (output, x) = resolve(table, points.state);
    let (output, x) = output.zip(x)?;
    let (axis, column) = (&table.axes[x], &table.outputs[output]);
    let curves = table.curves(&axis.name);
    let lines: Vec<(Vec<f64>, Vec<f64>)> = curves
        .iter()
        .map(|curve| curve_points(table, points.values, x, curve))
        .collect();
    let scales = PlotScales::of(&lines)?;
    // A page has no symbols to tell the third quantity's levels by, so they
    // take further dashes.
    let second = |curve: &SweepCurve| curve.levels.get(1).copied();
    let dashes = curves
        .iter()
        .filter_map(second)
        .max()
        .map_or(0, |most| most + 1);
    let mut drawn = Vec::with_capacity(2 * curves.len());
    for (index, (curve, (xs, ys))) in curves.iter().zip(lines).enumerate() {
        let level = curve.levels.first().copied().unwrap_or(0);
        let ink = traces[level % traces.len()];
        let dash = second(curve).and_then(|second| {
            let third = curve.levels.get(2).copied().unwrap_or(0);
            let style = Trace::new(&[], &[], ink).dash_style(second + dashes * third);
            style.look(0, false).dash
        });
        let name = if curve.label.is_empty() {
            output_head(table, output, points.state.at)
        } else {
            curve.label.clone()
        };
        let line = DrawnCurve {
            identity: format!("curve:{index}"),
            label: name.clone(),
            family: Some(name),
            ink: [ink.r(), ink.g(), ink.b()],
            dash,
            join: DrawnJoin::Line,
            x: xs.into(),
            y: ys.into(),
            sum_of: Vec::new(),
        };
        let dots = DrawnCurve {
            identity: format!("points:{index}"),
            join: DrawnJoin::Points,
            ..line.clone()
        };
        drawn.extend([line, dots]);
    }
    Some(DrawnStrip {
        analysis_id,
        title: format!(
            "{} against {}",
            output_head(table, output, points.state.at),
            axis.name
        ),
        abscissa: DrawnAbscissa {
            quantity: axis.name.clone(),
            unit: axis.unit.clone(),
            logarithmic: scales.log,
            window: plot_view.x.unwrap_or(scales.x),
        },
        lanes: Vec::new(),
        panes: vec![DrawnPane {
            axes: vec![DrawnAxis {
                key: column.name.clone(),
                unit: column.unit.clone(),
                logarithmic: false,
                range: plot_view.y,
                curves: drawn,
            }],
        }],
        interpolation: CursorInterpolation::default(),
        cursors: [None, None],
        markers: Vec::new(),
        notes: Vec::new(),
    })
}

/// What the points' table lists: every swept quantity, every output that is
/// one value a point, and the signal drawn, read where the reader asked.
struct PointRows<'a> {
    points: SweepPoints<'a>,
    /// The outputs of one value a point.
    listed: Vec<usize>,
    drawn_signal: Option<usize>,
    /// Each swept number's spellings, its digits ending in one column
    /// whatever prefix each takes; `None` for a swept name, a process corner.
    swept: Vec<Option<Vec<String>>>,
}

impl<'a> PointRows<'a> {
    fn of(points: &SweepPoints<'a>, output: Option<usize>) -> Self {
        let table = points.table;
        Self {
            points: *points,
            listed: (0..table.outputs.len())
                .filter(|&index| table.outputs[index].kind != OutputKind::Signal)
                .collect(),
            drawn_signal: output.filter(|&output| table.outputs[output].kind == OutputKind::Signal),
            swept: table
                .axes
                .iter()
                .map(|axis| axis.is_numeric().then(|| slotted_spellings(axis)))
                .collect(),
        }
    }

    /// The heads: each names a quantity, whose cells carry its value and
    /// unit.
    fn heads(&self) -> Vec<String> {
        let table = self.points.table;
        let mut heads: Vec<String> = table.axes.iter().map(|axis| axis.name.clone()).collect();
        heads.extend(
            self.listed
                .iter()
                .map(|&index| table.outputs[index].name.clone()),
        );
        heads.extend(
            self.drawn_signal
                .map(|signal| output_head(table, signal, self.points.state.at)),
        );
        heads
    }

    /// The cells of the point at `row`.
    fn cells(&self, row: usize) -> Vec<Cell> {
        let table = self.points.table;
        let number = |value: Option<f64>, unit: &str| match value {
            Some(value) => Cell::number(fmt_si_significant(
                value,
                unit,
                self.points.significant_digits,
            ))
            .sort_by(SortKey::Number(value)),
            None => Cell::absent(),
        };
        let mut cells: Vec<Cell> = table
            .axes
            .iter()
            .zip(&self.swept)
            .map(|(axis, slotted)| {
                match (
                    slotted.as_ref().and_then(|cells| cells.get(row)),
                    axis.number(row),
                ) {
                    (Some(spelled), Some(value)) => {
                        Cell::number(spelled.clone()).sort_by(SortKey::Number(value))
                    }
                    _ => Cell::text(axis.spelled(row)),
                }
            })
            .collect();
        cells.extend(self.listed.iter().map(|&index| {
            let column = &table.outputs[index];
            number(column.values.get(row).copied().flatten(), &column.unit)
        }));
        cells.extend(self.drawn_signal.map(|signal| {
            number(
                self.points.values.get(row).copied().flatten(),
                &table.outputs[signal].unit,
            )
        }));
        cells
    }
}

/// What the reader did on the sheet this frame.
#[derive(Default)]
pub struct SweepResponse {
    pub view: plot::ViewChange,
    /// The swept quantity the reader chose to stand on X.
    pub x: Option<String>,
    /// The plot as drawn, for the host's axis fields.
    pub plot: Option<plot::PlotResponse>,
    /// The reader asked for the points in the table.
    pub open_points: bool,
    pub selection: PointSelection,
}

/// Whether the reader let go of the selected point: Escape, where it does not
/// close a menu or a list, or leave a field being typed in.
fn lets_go(ui: &Ui) -> bool {
    let ctx = ui.ctx();
    let typing = ctx.text_edit_focused();
    // A field lets go of the keyboard on Escape before anything is drawn, so
    // the frame before says whether one held it.
    let was_typing = ctx.data_mut(|data| {
        let held =
            data.get_temp_mut_or_default::<bool>(egui::Id::new("rspice.results.sweep.typing"));
        std::mem::replace(held, typing)
    });
    ctx.input(|input| input.key_pressed(egui::Key::Escape))
        && !typing
        && !was_typing
        && !egui::Popup::is_any_open(ctx)
        && !rspice_ui_kit::widgets::menu_was_open(ctx)
}

/// Draw the value against the swept quantity.
pub fn show(
    ui: &mut Ui,
    view: Option<SweepView<'_>>,
    cache: &mut plot::DecimationCache,
) -> SweepResponse {
    let mut response = SweepResponse::default();
    let Some(view) = view else {
        well_hint(ui, ABSENT_STATE);
        return response;
    };
    if view.selected.is_some() && lets_go(ui) {
        response.selection = PointSelection::Cleared;
    }
    let (output, x) = resolve(view.table, view.state);
    if let Some((_, x)) = output.zip(x) {
        draw_plot(ui, &view, x, cache, &mut response);
    } else if x.is_none() {
        response.open_points = well_hint_leading(ui, NO_NUMERIC_AXIS, OPEN_POINTS);
    }
    response
}

/// The curves the sheet draws of a family: a value against a swept
/// quantity, one curve for each value of the others.
pub struct DrawnSweep<'a> {
    pub x: &'a rspice_results::sweep_table::SweptAxis,
    pub output: &'a rspice_results::sweep_table::SweepOutput,
    /// What the value is called, and where it is read.
    pub head: String,
    pub curves: Vec<SweepCurve>,
    pub points: Vec<(Vec<f64>, Vec<f64>)>,
    /// The quantity spans decades, so its axis is logarithmic.
    pub logarithmic: bool,
}

impl<'a> DrawnSweep<'a> {
    /// `None` when the family has no value, or no quantity that is a number.
    #[must_use]
    pub fn of(
        table: &'a SweepTable,
        values: &[Option<f64>],
        state: &SweepSheetState,
    ) -> Option<Self> {
        let (output, x) = resolve(table, state);
        let (output, x) = (output?, x?);
        let axis = &table.axes[x];
        let curves = table.curves(&axis.name);
        let points: Vec<(Vec<f64>, Vec<f64>)> = curves
            .iter()
            .map(|curve| curve_points(table, values, x, curve))
            .collect();
        Some(Self {
            x: axis,
            output: &table.outputs[output],
            head: output_head(table, output, state.at),
            curves,
            logarithmic: PlotScales::of(&points).is_some_and(|scales| scales.log),
            points,
        })
    }
}

/// List the points on the Table tab, a row for each, the selected point's row
/// selected; returns what the reader did to that selection.
pub fn show_points(ui: &mut Ui, view: &SweepView<'_>) -> PointSelection {
    let let_go = view.selected.is_some() && lets_go(ui);
    let (output, _) = resolve(view.table, view.state);
    let points = PointRows::of(&view.points(), output);
    let selection = points_table(ui, view, &points, ui.available_height());
    if let_go {
        PointSelection::Cleared
    } else {
        selection
    }
}

/// One curve's points in ascending X, the rows with no value left out.
fn curve_points(
    table: &SweepTable,
    values: &[Option<f64>],
    x: usize,
    curve: &SweepCurve,
) -> (Vec<f64>, Vec<f64>) {
    curve
        .rows
        .iter()
        .filter_map(|&row| Some((table.axes[x].number(row)?, (*values.get(row)?)?)))
        .unzip()
}

/// The scales that hold every curve whole.
struct PlotScales {
    /// A sweep across decades is read on a logarithmic axis, as a decade
    /// `.STEP` is declared.
    log: bool,
    x: (f64, f64),
    y: (f64, f64),
}

impl PlotScales {
    /// The scales of `curves`, or `None` where no point has a value.
    fn of(curves: &[(Vec<f64>, Vec<f64>)]) -> Option<Self> {
        let extent = |values: &mut dyn Iterator<Item = f64>| {
            values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), value| {
                (lo.min(value), hi.max(value))
            })
        };
        let (x_lo, x_hi) = extent(&mut curves.iter().flat_map(|(xs, _)| xs.iter().copied()));
        let y = extent(&mut curves.iter().flat_map(|(_, ys)| ys.iter().copied()));
        if curves.iter().all(|(_, ys)| ys.is_empty()) {
            return None;
        }
        let log = x_lo > 0.0 && x_hi / x_lo >= 100.0;
        Some(Self {
            log,
            x: if log {
                (x_lo, x_hi)
            } else {
                plot::padded_fit((x_lo, x_hi))
            },
            y: plot::padded_fit(y),
        })
    }
}

/// The colour of the curve that holds `level` of the first other quantity.
fn curve_color(ui: &Ui, level: usize) -> egui::Color32 {
    let traces = Tokens::get(ui.ctx()).color.traces;
    traces[level % traces.len()]
}

/// The radii of the two rings round a selected point, in points, and how far
/// the outer one reaches: a dot fills the room inside them.
const RINGS: [f32; 2] = [6.0, 8.0];
const RING_REACH: f32 = 9.0;

/// Ring the selected point `at` in the colour of selected things, and in that
/// of its curve round it, as a selected root or mode is ringed.
fn ring_point(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    pane: egui::Rect,
    at: (f64, f64),
    [accent, curve]: [egui::Color32; 2],
) {
    let center = egui::pos2(mapper.x(at.0), mapper.y(at.1));
    if !mapper.rect.expand(0.5).contains(center) {
        return;
    }
    // A point on the plot's edge keeps its whole ring.
    let mut painter = painter.clone();
    painter.set_clip_rect(mapper.rect.expand(RING_REACH).intersect(pane));
    painter.circle_stroke(center, RINGS[0], egui::Stroke::new(1.5, accent));
    painter.circle_stroke(center, RINGS[1], egui::Stroke::new(1.8, curve));
}

/// What a screen reader is told the plot draws.
const PLOT_DETAIL: &str =
    "Each point's value against the swept quantity, a curve per value of the others";

fn draw_plot(
    ui: &mut Ui,
    view: &SweepView<'_>,
    x: usize,
    cache: &mut plot::DecimationCache,
    response: &mut SweepResponse,
) {
    let table = view.table;
    let digits = view.significant_digits;
    let Some(DrawnSweep {
        x: axis,
        output: column,
        head,
        curves,
        points,
        ..
    }) = DrawnSweep::of(table, view.values, view.state)
    else {
        return;
    };
    let legend: Vec<LegendChip<'_>> = if curves.len() > 1 {
        curves
            .iter()
            .map(|curve| LegendChip {
                name: &curve.label,
                color: curve_color(ui, curve.levels.first().copied().unwrap_or(0)),
                on: true,
                glyph: LegendGlyph::Line,
            })
            .collect()
    } else {
        Vec::new()
    };
    let count = table.rows.len();
    let selected = view.selected.filter(|row| *row < count);
    let subtitle = match selected {
        Some(row) => format!(
            "{head} against {} \u{b7} {} selected \u{b7} Esc clears",
            axis.name, table.rows[row]
        ),
        None => format!(
            "{head} against {} · {count} point{}",
            axis.name,
            if count == 1 { "" } else { "s" }
        ),
    };
    StripHeader::new(view.kind_tag, &subtitle, &legend).show(ui);

    let Some(PlotScales {
        log,
        x: fitted_x,
        y: fitted_y,
    }) = PlotScales::of(&points)
    else {
        well_hint(ui, &format!("No point measured {}", column.name));
        return;
    };
    let x_axis = match view.plot_view.x.unwrap_or(fitted_x) {
        (lo, hi) if log => Axis::log_decades(lo, hi, &axis.unit),
        (lo, hi) => Axis::linear_with(lo, hi, &axis.unit, 7),
    }
    .with_label(&axis.name);
    let (y0, y1) = view.plot_view.y.unwrap_or(fitted_y);
    let y_axis = Axis::linear_with(y0, y1, &column.unit, 7).with_label(&column.name);
    let selected_value = selected.and_then(|row| view.values.get(row).copied().flatten());
    let detail = selected.map_or(std::borrow::Cow::Borrowed(PLOT_DETAIL), |row| {
        let value = selected_value.map_or_else(
            || "no value".to_owned(),
            |value| fmt_si_significant(value, &column.unit, digits),
        );
        let point = &table.rows[row];
        format!("{PLOT_DETAIL}. Selected point: {point}, {head} {value}").into()
    });
    let mut spec = PlotSpec::new(
        x_axis,
        if log { XScale::Log10 } else { XScale::Linear },
        y_axis,
    )
    .with_significant_digits(digits)
    .with_x_bounds(fitted_x)
    .accessible_name("Sweep")
    .accessible_detail(&detail);
    // What is drawn is one output against one quantity, read where the reader
    // asked: another choice is another curve.
    let chosen = (&column.name, &axis.name, view.state.at.map(f64::to_bits));
    for (index, (curve, (xs, ys))) in curves.iter().zip(&points).enumerate() {
        let color = curve_color(ui, curve.levels.first().copied().unwrap_or(0));
        let mut trace = Trace::new(xs, ys, color)
            .show_single_point()
            .cache_key(view.result.part(("curve", chosen, index)));
        if let Some(&dash) = curve.levels.get(1) {
            trace = trace.dash_style(dash);
        }
        if let Some(&marker) = curve.levels.get(2) {
            trace = trace.marker_style(marker);
        }
        spec.traces.push(trace);
        // Each point is a dot where it was measured; the line between two
        // is only the eye's guide.
        spec.traces.push(
            Trace::new(xs, ys, color)
                .draw(plot::DrawMode::Points)
                .width(4.0)
                .cache_key(view.result.part(("points", chosen, index))),
        );
    }
    let ringed = selected.and_then(|row| {
        let curve = curves.iter().find(|curve| curve.rows.contains(&row))?;
        let level = curve.levels.first().copied().unwrap_or(0);
        let at = (axis.number(row)?, selected_value?);
        Some((at, curve_color(ui, level)))
    });
    if let Some((at, curve)) = ringed {
        let (pane, accent) = (ui.clip_rect(), Tokens::get(ui.ctx()).color.accent);
        spec.overlay = Some(Box::new(move |painter, mapper| {
            ring_point(painter, mapper, pane, at, [accent, curve]);
        }));
    }
    let readout = |at: f64| {
        curves
            .iter()
            .zip(&points)
            .filter_map(|(curve, (xs, ys))| {
                let nearest = xs
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (**a - at).abs().total_cmp(&(**b - at).abs()))?
                    .0;
                let name = if curve.label.is_empty() {
                    format!(
                        "{} = {}",
                        axis.name,
                        fmt_si_significant(xs[nearest], &axis.unit, digits)
                    )
                } else {
                    curve.label.clone()
                };
                Some((name, fmt_si_significant(ys[nearest], &column.unit, digits)))
            })
            .collect::<Vec<_>>()
    };
    let drawn = plot::show(ui, &spec, cache, None, Some(&readout));
    response.view = drawn.view;
    if let Some(caption) = drawn.x_label_rect {
        response.x = swap_menu(ui, caption, table, x);
    }
    response.plot = Some(drawn);
}

/// The X caption's menu: which swept quantity the value is drawn against,
/// the others becoming the family's curves.
fn swap_menu(ui: &mut Ui, caption: egui::Rect, table: &SweepTable, x: usize) -> Option<String> {
    let numeric: Vec<&str> = table
        .numeric_axes()
        .map(|axis| axis.name.as_str())
        .collect();
    if numeric.len() < 2 {
        return None;
    }
    let label = ui
        .interact(
            caption.expand(2.0),
            ui.id().with("rspice.results.sweep-x-caption"),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Swap sweep variable: choose which swept quantity stands on X");
    label.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("Swap sweep variable, {} on X", table.axes[x].name),
        )
    });
    rspice_ui_kit::theme::paint_focus_ring(ui, &label, caption.expand(2.0));
    if label.hovered()
        || egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&label))
    {
        ui.painter().hline(
            caption.x_range(),
            caption.bottom(),
            egui::Stroke::new(1.0, Tokens::get(ui.ctx()).color.text_dim),
        );
    }
    rspice_ui_kit::widgets::menu_popup(&label)
        .show(|ui| {
            ui.label(egui::RichText::new("Swap sweep variable").weak());
            let mut chosen = None;
            for name in &numeric {
                if ui.radio(table.axes[x].name == *name, *name).clicked() {
                    chosen = Some((*name).to_owned());
                    ui.close();
                }
            }
            chosen
        })
        .and_then(|shown| shown.inner)
}

/// Each row of a swept number as the netlist spells it, `2k`, `500`,
/// `1Meg`, with its scale suffix held in a slot as wide as the column's
/// widest, so right-aligned in mono the digits of every row end in one
/// column: `500 `, ` 2k`. A unit that takes no prefix, `125 °C`, has no slot.
fn slotted_spellings(axis: &rspice_results::sweep_table::SweptAxis) -> Vec<String> {
    let unit = axis.unit.as_str();
    let spelled: Vec<String> = (0..axis.values.len())
        .map(|row| axis.spelled(row))
        .collect();
    if !(unit.is_empty() || rspice_results::number_format::unit_takes_prefix(unit)) {
        return spelled;
    }
    let split: Vec<(&str, &str)> = spelled
        .iter()
        .map(|text| {
            let body = text.strip_suffix(unit).unwrap_or(text);
            let digits = body.trim_end_matches(|c: char| c.is_alphabetic());
            (digits, &body[digits.len()..])
        })
        .collect();
    let slot = split
        .iter()
        .map(|(_, prefix)| prefix.chars().count())
        .max()
        .unwrap_or(0);
    split
        .iter()
        .map(|(digits, prefix)| {
            let blank = slot - prefix.chars().count();
            format!("{digits}{prefix}{}{unit}", " ".repeat(blank))
        })
        .collect()
}

/// The points' table: a column per swept quantity, as the netlist states
/// it, then a column per measured value, and the drawn signal's value when
/// a signal is drawn. Returns what the reader did to the selected row.
fn points_table(
    ui: &mut Ui,
    view: &SweepView<'_>,
    points: &PointRows<'_>,
    height: f32,
) -> PointSelection {
    let table = view.table;
    let digits = view.significant_digits;
    let PointRows {
        listed,
        drawn_signal,
        swept,
        ..
    } = points;
    let drawn_signal = *drawn_signal;
    let columns: Vec<Column> = points
        .heads()
        .into_iter()
        .enumerate()
        .map(|(column, head)| {
            let measured = column.checked_sub(swept.len());
            let width = match measured {
                None => 56.0,
                Some(measured) if measured < listed.len() => 72.0,
                Some(_) => 96.0,
            };
            let named = measured.is_none() && swept[column].is_none();
            let column = Column::name(head, width);
            if named {
                column
            } else {
                column.align(Align::Right)
            }
        })
        .collect();
    let revision = view.result.part((
        "points-table",
        drawn_signal,
        view.state.at.map(f64::to_bits),
        digits,
    ));
    let reveal = view.state.selected.is_some_and(|selected| selected.reveal);
    let (asked, selection) = with_table_state(ui, "sweep", |ui, state| {
        // The plot and the list mark one point, which the reader may have
        // selected or let go of elsewhere.
        if state.selected_row() != view.selected {
            match view.selected {
                Some(row) => state.select(row, None),
                None => {
                    state.selection = None;
                    state.others.clear();
                    state.anchor = None;
                }
            }
        }
        let shown = DataTable::new("rspice.results.sweep", &columns, table.rows.len())
            .state(state)
            .freeze(1)
            .revision(revision)
            .max_height(height)
            .reveal_selection(view.selected.is_some() && reveal)
            .show(ui, |row| points.cells(row));
        let selection = match state.selected_row() {
            _ if !shown.selection_changed => PointSelection::Kept,
            Some(row) => PointSelection::Chosen(row),
            None => PointSelection::Cleared,
        };
        (shown.context_menu, selection)
    });
    table_row_menu(ui, "sweep", asked, |ui, row| {
        if ui.button("Copy exact row").clicked() {
            let mut fields: Vec<String> = table.axes.iter().map(|axis| axis.spelled(row)).collect();
            fields.extend(listed.iter().map(|&index| {
                table.outputs[index]
                    .values
                    .get(row)
                    .copied()
                    .flatten()
                    .map_or_else(String::new, |value| format!("{value:.17e}"))
            }));
            if drawn_signal.is_some() {
                fields.push(
                    view.values
                        .get(row)
                        .copied()
                        .flatten()
                        .map_or_else(String::new, |value| format!("{value:.17e}")),
                );
            }
            ui.ctx().copy_text(fields.join("\t"));
            ui.close();
        }
    });
    selection
}

#[cfg(test)]
mod tests;
