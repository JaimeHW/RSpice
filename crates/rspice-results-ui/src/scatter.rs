//! SCATTER — one Monte-Carlo population read as a correlation: a point per
//! trial, the requirement windows of the measured axes, a least-squares fit,
//! and a data-space brush that selects trials.
//!
//! Every point is one retained trial. Nothing is smoothed, binned or
//! resampled, and a sampled variable is only ever laid against a measurement
//! when the result says the two are indexed the same way — see
//! [`rspice_results::population`].

use egui::Ui;
use rspice_results::family_measurements::trial_number;
use rspice_results::number_format::grouped_count;
use rspice_results::result_presentation::ResultIdentity;

use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::{
    self, Axis, InteractionMode, PlotSpec, XScale, fmt_column_reading, fmt_si_significant,
};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::table::{Align, Cell, DataTable, SortKey, Tone};
use rspice_ui_kit::widgets::{Button, SegmentedWidth, segmented, select};

use crate::fft::view::columns::{Fitting, fitted};
use crate::presentation::{PlotView, well_hint};
use crate::printed::{PrintedTable, printed_card};
use crate::requirement_lines::{self, PlotWithRequirements, RequirementLine};
use crate::strip::{self, LegendChip};
use rspice_results::population::{
    self, ColumnKind, PopulationColumn, PopulationData, TrialStatus, UNPAIRED_REASON,
};

/// What the reader is told when the run carries no sampled population.
const ABSENT_STATE: &str = "No Monte Carlo population in this run — run a Monte Carlo analysis";

/// Session controls for the scatter sheet.
#[derive(Debug, Clone)]
pub struct ScatterSheetState {
    /// Column names, never ordinals: a re-run that retains one measurement
    /// fewer must not silently move the reader onto a different axis.
    pub x: Option<String>,
    pub y: Option<String>,
    pub color_by_status: bool,
    pub fit: bool,
    /// The brush rectangle in data space: x0, y0, x1, y1.
    pub brush: Option<[f64; 4]>,
}

impl Default for ScatterSheetState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            color_by_status: true,
            fit: true,
            brush: None,
        }
    }
}

/// The two columns the sheet is drawing, and whether they may be read
/// together at all.
struct Pair {
    x: usize,
    y: usize,
}

/// Column order for the X select: what was swept first, then what was
/// measured. For Y the other way round — a correlation is read as a
/// measurement against a cause.
fn axis_order(plan: &PopulationData, measurements_first: bool) -> Vec<usize> {
    let mut order = (0..plan.columns.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| {
        let measured = plan.columns[*index].kind == ColumnKind::Measurement;
        (u8::from(measured != measurements_first), *index)
    });
    order
}

fn column_index(plan: &PopulationData, name: Option<&str>, fallback: usize) -> usize {
    name.and_then(|name| plan.column_index(name))
        .unwrap_or(fallback)
}

const ONE_COLUMN_REASON: &str = "This Monte Carlo retained one column — a correlation needs two";

/// Which two columns are on the axes this frame.
fn active_pair(plan: &PopulationData, sheet: &ScatterSheetState) -> Option<Pair> {
    if plan.columns.len() < 2 {
        return None;
    }
    let x_order = axis_order(plan, false);
    let y_order = axis_order(plan, true);
    let x = column_index(plan, sheet.x.as_deref(), *x_order.first()?);
    let default_y = y_order.iter().copied().find(|index| *index != x)?;
    let y = column_index(plan, sheet.y.as_deref(), default_y);
    Some(Pair { x, y })
}

/// The trials both columns measured, as (row, x, y).
fn paired_points(plan: &PopulationData, pair: &Pair) -> Vec<(usize, f64, f64)> {
    let (x_column, y_column) = (&plan.columns[pair.x], &plan.columns[pair.y]);
    if !plan.columns_are_paired(x_column, y_column) {
        return Vec::new();
    }
    (0..plan.trial_count())
        .filter_map(|row| {
            let x = x_column.values.get(row).copied().flatten()?;
            let y = y_column.values.get(row).copied().flatten()?;
            Some((row, x, y))
        })
        .collect()
}

/// The interval one axis is ruled over: the measured span padded, widened to
/// take in a nearby requirement bound so the margin is visible.
fn axis_range(values: &[f64], column: &PopulationColumn) -> (f64, f64) {
    let mut low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let mut high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !(low.is_finite() && high.is_finite()) {
        return (0.0, 1.0);
    }
    if (high - low).abs() <= f64::EPSILON * high.abs().max(1.0) {
        let pad = if low == 0.0 { 1.0 } else { low.abs() * 1.0e-3 };
        return (low - pad, high + pad);
    }
    let span = high - low;
    // A bound further than a quarter of the span outside the data would
    // squash the cloud to a line; the register still counts what is beyond it.
    if let Some(limit) = column.limit.as_ref() {
        for bound in [limit.min(), limit.max()].into_iter().flatten() {
            if bound > high && bound - high <= span * 0.25 {
                high = bound;
            }
            if bound < low && low - bound <= span * 0.25 {
                low = bound;
            }
        }
    }
    let pad = (high - low) * 0.06;
    (low - pad, high + pad)
}

/// The cloud the sheet draws: one point for each trial that measured both
/// columns.
pub struct Cloud<'a> {
    pub x: &'a PopulationColumn,
    pub y: &'a PopulationColumn,
    /// The trial's row in the population, then its x and y.
    pub points: Vec<(usize, f64, f64)>,
    pub x_range: (f64, f64),
    pub y_range: (f64, f64),
}

/// What the sheet puts on its axes at `sheet`'s settings, or why it draws
/// nothing.
pub fn cloud<'a>(
    plan: &'a PopulationData,
    sheet: &ScatterSheetState,
) -> Result<Cloud<'a>, &'static str> {
    let pair = active_pair(plan, sheet).ok_or(ONE_COLUMN_REASON)?;
    let (x, y) = (&plan.columns[pair.x], &plan.columns[pair.y]);
    if !plan.columns_are_paired(x, y) {
        return Err(UNPAIRED_REASON);
    }
    let points = paired_points(plan, &pair);
    if points.len() < 2 {
        return Err("Fewer than two trials measured both of these columns");
    }
    let xs = points.iter().map(|(_, x, _)| *x).collect::<Vec<_>>();
    let ys = points.iter().map(|(_, _, y)| *y).collect::<Vec<_>>();
    Ok(Cloud {
        x_range: axis_range(&xs, x),
        y_range: axis_range(&ys, y),
        x,
        y,
        points,
    })
}

// ---------------------------------------------------------------------------
// the sheet bar
// ---------------------------------------------------------------------------

/// The domain controls this sheet owns, drawn left-aligned in the sheet bar.
pub fn domain_bar(
    ui: &mut Ui,
    population: Option<&PopulationData>,
    state: &mut ScatterSheetState,
    show_limits: &mut bool,
) -> bool {
    let Some(plan) = population else {
        return false;
    };
    let Some(pair) = active_pair(plan, state) else {
        return false;
    };

    let names = plan
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    let x_options = axis_order(plan, false)
        .into_iter()
        .map(|index| names[index].clone())
        .collect::<Vec<_>>();
    let y_options = axis_order(plan, true)
        .into_iter()
        .map(|index| names[index].clone())
        .collect::<Vec<_>>();

    if let Some(picked) = select(
        ui,
        "rspice.results.scatter.x",
        "Scatter X column",
        &names[pair.x],
        &x_options,
        150.0,
    ) {
        state.x = x_options.get(picked).cloned();
        state.brush = None;
    }
    if let Some(picked) = select(
        ui,
        "rspice.results.scatter.y",
        "Scatter Y column",
        &names[pair.y],
        &y_options,
        150.0,
    ) {
        state.y = y_options.get(picked).cloned();
        state.brush = None;
    }

    let mut colour = usize::from(!state.color_by_status);
    if segmented(
        ui,
        "rspice.results.scatter.colour",
        &["pass / fail", "none"],
        &mut colour,
        SegmentedWidth::Natural,
    ) {
        state.color_by_status = colour == 0;
    }

    let fit = state.fit;
    let response = Button::new("Fit")
        .selected(fit)
        .show(ui)
        .on_hover_text(if fit {
            "Least-squares line and its correlation"
        } else {
            "No fit drawn"
        });
    if response.clicked() {
        state.fit = !fit;
    }

    let limits = *show_limits;
    let response = Button::new("Limits")
        .selected(limits)
        .show(ui)
        .on_hover_text(if limits {
            "Requirement windows shaded on the violating side"
        } else {
            "Requirement windows hidden"
        });
    if response.clicked() {
        *show_limits = !limits;
    }

    let response = Button::new("\u{21c4}")
        .mono()
        .accessible_label("Swap the two axes")
        .show(ui)
        .on_hover_text("Swap the two axes");
    if response.clicked() {
        let scatter = &mut *state;
        std::mem::swap(&mut scatter.x, &mut scatter.y);
        if scatter.x.is_none() {
            scatter.x = Some(names[pair.y].clone());
        }
        if scatter.y.is_none() {
            scatter.y = Some(names[pair.x].clone());
        }
        state.brush = None;
    }

    let t = Tokens::get(ui.ctx());
    let variables = plan
        .columns
        .iter()
        .filter(|column| column.kind == ColumnKind::SampledVariable)
        .count();
    ui.add_space(8.0);
    // Truncated, not wrapped: the bar is one row, and a readout that
    // outgrows the space left by the controls draws over the export menu.
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "{} trials \u{b7} {variables} sampled \u{b7} {} measured",
                grouped_count(plan.trial_count()),
                plan.columns.len() - variables
            ))
            .font(theme::mono(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
        )
        .truncate(),
    );
    true
}

fn clear_selection(state: &mut ScatterSheetState, members: &mut Vec<usize>) {
    members.clear();
    state.brush = None;
}

// ---------------------------------------------------------------------------
// center view
// ---------------------------------------------------------------------------

/// Render the scatter sheet.
///
/// `view` is the window the sheet's viewport holds, one axis or both: what
/// the inspector's range fields set and the plot's own zoom writes back
/// through the returned response. An axis it leaves free fits the cloud.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    population: Option<&PopulationData>,
    state: &mut ScatterSheetState,
    view: PlotView,
    members: &mut Vec<usize>,
    show_limits: bool,
    cache: &mut plot::DecimationCache,
    significant_digits: usize,
) -> Option<PlotWithRequirements> {
    let Some(plan) = population else {
        well_hint(ui, ABSENT_STATE);
        return None;
    };
    if let Some(note) = &plan.requirement_note {
        crate::presentation::panel_note(ui, note);
    }
    let Cloud {
        x: x_column,
        y: y_column,
        points,
        x_range,
        y_range,
    } = match cloud(plan, state) {
        Ok(cloud) => cloud,
        Err(reason) => {
            well_hint(ui, reason);
            return None;
        }
    };

    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let sheet = state.clone();

    let failing = points
        .iter()
        .filter(|(row, _, _)| plan.status.get(*row) == Some(&TrialStatus::Failing))
        .count();
    let subtitle = if members.is_empty() {
        format!(
            "{} vs {} \u{b7} {} trials \u{b7} {} failing",
            y_column.name,
            x_column.name,
            grouped_count(points.len()),
            grouped_count(failing)
        )
    } else {
        format!(
            "{} vs {} \u{b7} {} trials selected \u{b7} Esc clears",
            y_column.name,
            x_column.name,
            grouped_count(members.len())
        )
    };
    // A trial in the first trace hue and a failing one in the error ink, so
    // only a failure reads as one; the fit is a neutral line over them, as
    // the histogram draws its fitted normal.
    let mut legend = vec![LegendChip {
        name: "trial",
        color: c.traces[0],
        on: true,
        glyph: strip::LegendGlyph::Dot,
    }];
    if sheet.color_by_status && failing > 0 {
        legend.push(LegendChip {
            name: "failing trial",
            color: c.err,
            on: true,
            glyph: strip::LegendGlyph::Cross,
        });
    }
    if sheet.fit {
        legend.push(LegendChip {
            name: "least-squares fit",
            color: c.text,
            on: true,
            glyph: strip::LegendGlyph::Line,
        });
    }
    if show_limits && (x_column.limit.is_some() || y_column.limit.is_some()) {
        legend.push(LegendChip {
            name: "requirement window",
            color: c.err,
            on: true,
            glyph: strip::LegendGlyph::Line,
        });
    }
    strip::StripHeader::new("MC", &subtitle, &legend).show(ui);

    let xs = points.iter().map(|(_, x, _)| *x).collect::<Vec<_>>();
    let ys = points.iter().map(|(_, _, y)| *y).collect::<Vec<_>>();
    let (x0, x1) = view.x.unwrap_or(x_range);
    let (y0, y1) = view.y.unwrap_or(y_range);

    let accessible = format!(
        "{} against {}; {} trials, {} failing. \
         Drag to brush a rectangle of trials, click to select one, Escape clears.",
        y_column.name,
        x_column.name,
        grouped_count(points.len()),
        grouped_count(failing)
    );
    let mut spec = PlotSpec::new(
        Axis::linear(x0, x1, x_column.unit.clone()).with_label(x_column.name.clone()),
        XScale::Linear,
        Axis::linear(y0, y1, y_column.unit.clone()).with_label(y_column.name.clone()),
    )
    .accessible_name("Monte Carlo correlation")
    .accessible_detail(&accessible)
    .pinch_zooms_both_axes();

    let fit = sheet
        .fit
        .then(|| population::least_squares(&xs, &ys))
        .flatten();
    let selected = members.clone();
    let painted = PaintedCloud {
        points: points.clone(),
        status: plan.status.clone(),
        selected,
        colour_by_status: sheet.color_by_status,
        fit,
        x_limit: show_limits.then(|| x_column.limit.clone()).flatten(),
        y_limit: show_limits.then(|| y_column.limit.clone()).flatten(),
        brush: sheet.brush,
        colors: CloudColors {
            point: c.traces[0],
            failing: c.err,
            selected: c.accent,
            fit: c.text,
            wash: c.err.gamma_multiply(0.09),
            limit: c.err,
        },
    };
    spec.underlay = Some(Box::new(move |painter, mapper| {
        painted.draw(painter, mapper)
    }));

    // Select mode: the primary drag is the brush, so the plot must not also
    // pan under it.
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    let response = plot::show(ui, &spec, cache, None, None);

    apply_input(ui, state, members, &points, &response, ((x0, x1), (y0, y1)));
    paint_hover_card(
        ui,
        plan,
        &points,
        &response,
        ((x0, x1), (y0, y1)),
        (&x_column.unit, &y_column.unit),
        significant_digits,
    );
    let mut lines = Vec::new();
    if show_limits {
        let bounds = |column: &PopulationColumn| {
            column.limit.as_ref().map_or_else(Vec::new, |limit| {
                [limit.min(), limit.max()].into_iter().flatten().collect()
            })
        };
        for x in bounds(x_column) {
            lines.push((RequirementLine::Vertical { x }, &x_column.name));
        }
        for y in bounds(y_column) {
            lines.push((RequirementLine::across(y), &y_column.name));
        }
    }
    let actions = lines
        .iter()
        .map(|(line, name)| (*line, requirement_lines::specification_action(name)))
        .collect::<Vec<_>>();
    let open_specification = requirement_lines::follow(ui, &response, XScale::Linear, &actions)
        .map(|index| lines[index].1.clone());
    Some(PlotWithRequirements {
        plot: response,
        open_specification,
    })
}

#[derive(Clone, Copy)]
struct CloudColors {
    point: egui::Color32,
    failing: egui::Color32,
    selected: egui::Color32,
    fit: egui::Color32,
    wash: egui::Color32,
    limit: egui::Color32,
}

/// Everything the underlay draws, owned so the closure outlives the borrow.
struct PaintedCloud {
    points: Vec<(usize, f64, f64)>,
    status: Vec<TrialStatus>,
    selected: Vec<usize>,
    colour_by_status: bool,
    fit: Option<(f64, f64)>,
    x_limit: Option<population::PopulationLimit>,
    y_limit: Option<population::PopulationLimit>,
    brush: Option<[f64; 4]>,
    colors: CloudColors,
}

impl PaintedCloud {
    fn draw(&self, painter: &egui::Painter, mapper: &plot::PlotMapper) {
        // Requirement windows first: the violating side of each bound, washed.
        if let Some(limit) = self.x_limit.as_ref() {
            if let Some(min) = limit.min() {
                let right = mapper.x(min);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        mapper.rect.left_top(),
                        egui::pos2(right.min(mapper.rect.right()), mapper.rect.bottom()),
                    ),
                    0.0,
                    self.colors.wash,
                );
                self.vline(painter, mapper, right);
            }
            if let Some(max) = limit.max() {
                let left = mapper.x(max);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(left.max(mapper.rect.left()), mapper.rect.top()),
                        mapper.rect.right_bottom(),
                    ),
                    0.0,
                    self.colors.wash,
                );
                self.vline(painter, mapper, left);
            }
        }
        if let Some(limit) = self.y_limit.as_ref() {
            if let Some(min) = limit.min() {
                let bottom = mapper.y(min);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(mapper.rect.left(), bottom.max(mapper.rect.top())),
                        mapper.rect.right_bottom(),
                    ),
                    0.0,
                    self.colors.wash,
                );
                self.hline(painter, mapper, bottom);
            }
            if let Some(max) = limit.max() {
                let top = mapper.y(max);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        mapper.rect.left_top(),
                        egui::pos2(mapper.rect.right(), top.min(mapper.rect.bottom())),
                    ),
                    0.0,
                    self.colors.wash,
                );
                self.hline(painter, mapper, top);
            }
        }

        // The fit, under the cloud.
        if let Some((slope, intercept)) = self.fit {
            let left = mapper.rect.left();
            let right = mapper.rect.right();
            let at = |screen_x: f32| {
                let fraction = f64::from(screen_x - left) / f64::from(right - left).max(1.0);
                let data_x = self.x_at(mapper, fraction);
                mapper.y(slope * data_x + intercept)
            };
            painter.add(egui::Shape::dashed_line(
                &[egui::pos2(left, at(left)), egui::pos2(right, at(right))],
                egui::Stroke::new(1.4, self.colors.fit),
                6.0,
                4.0,
            ));
        }

        for (row, x, y) in &self.points {
            let point = egui::pos2(mapper.x(*x), mapper.y(*y));
            if !mapper.rect.contains(point) {
                continue;
            }
            let failing =
                self.colour_by_status && self.status.get(*row) == Some(&TrialStatus::Failing);
            let selected = self.selected.binary_search(row).is_ok();
            if failing {
                // A failing trial is an error cross, not a differently
                // coloured dot: colour alone is not a distinction.
                let arm = 3.0;
                let stroke = egui::Stroke::new(1.3, self.colors.failing);
                painter.line_segment(
                    [point + egui::vec2(-arm, -arm), point + egui::vec2(arm, arm)],
                    stroke,
                );
                painter.line_segment(
                    [point + egui::vec2(-arm, arm), point + egui::vec2(arm, -arm)],
                    stroke,
                );
            } else {
                painter.circle_filled(point, 1.8, self.colors.point);
            }
            if selected {
                painter.circle_stroke(point, 4.0, egui::Stroke::new(1.2, self.colors.selected));
            }
        }

        if let Some([bx0, by0, bx1, by1]) = self.brush {
            let rect = egui::Rect::from_two_pos(
                egui::pos2(mapper.x(bx0), mapper.y(by0)),
                egui::pos2(mapper.x(bx1), mapper.y(by1)),
            );
            painter.rect(
                rect.intersect(mapper.rect),
                0.0,
                self.colors.selected.gamma_multiply(0.08),
                egui::Stroke::new(1.0, self.colors.selected),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// Data-space X at a fraction of the plot width. The mapper only maps
    /// forward, and the fit line needs the inverse at the two edges.
    fn x_at(&self, mapper: &plot::PlotMapper, fraction: f64) -> f64 {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for (_, x, _) in &self.points {
            low = low.min(*x);
            high = high.max(*x);
        }
        // Recover the axis interval from two known screen positions.
        let (left, right) = (mapper.x(low), mapper.x(high));
        if (right - left).abs() < f32::EPSILON {
            return low;
        }
        let scale = (high - low) / f64::from(right - left);
        let axis_low = low - f64::from(left - mapper.rect.left()) * scale;
        let axis_high = high + f64::from(mapper.rect.right() - right) * scale;
        axis_low + fraction * (axis_high - axis_low)
    }

    fn vline(&self, painter: &egui::Painter, mapper: &plot::PlotMapper, x: f32) {
        if mapper.rect.x_range().contains(x) {
            painter.vline(
                x,
                mapper.rect.y_range(),
                egui::Stroke::new(1.0, self.colors.limit),
            );
        }
    }

    fn hline(&self, painter: &egui::Painter, mapper: &plot::PlotMapper, y: f32) {
        if mapper.rect.y_range().contains(y) {
            painter.hline(
                mapper.rect.x_range(),
                y,
                egui::Stroke::new(1.0, self.colors.limit),
            );
        }
    }
}

/// Screen position of one data point inside the drawn plot rectangle.
fn point_position(
    response: &plot::PlotResponse,
    ranges: ((f64, f64), (f64, f64)),
    x: f64,
    y: f64,
) -> egui::Pos2 {
    crate::presentation::xy_screen_pos(response.plot_rect, (x, y), ranges.0, ranges.1)
}

/// Data-space coordinates of a screen position.
fn data_position(
    response: &plot::PlotResponse,
    ranges: ((f64, f64), (f64, f64)),
    at: egui::Pos2,
) -> (f64, f64) {
    let rect = response.plot_rect;
    let fx = f64::from(at.x - rect.left()) / f64::from(rect.width().max(1.0));
    let fy = f64::from(rect.bottom() - at.y) / f64::from(rect.height().max(1.0));
    (
        ranges.0.0 + fx * (ranges.0.1 - ranges.0.0),
        ranges.1.0 + fy * (ranges.1.1 - ranges.1.0),
    )
}

fn nearest_point(
    response: &plot::PlotResponse,
    points: &[(usize, f64, f64)],
    ranges: ((f64, f64), (f64, f64)),
    at: egui::Pos2,
) -> Option<usize> {
    let mut best = 12.0_f32 * 12.0;
    let mut hit = None;
    for (row, x, y) in points {
        let distance = point_position(response, ranges, *x, *y).distance_sq(at);
        if distance < best {
            best = distance;
            hit = Some(*row);
        }
    }
    hit
}

/// Brush, click and keyboard, applied to the sheet's selection.
fn apply_input(
    ui: &Ui,
    state: &mut ScatterSheetState,
    members: &mut Vec<usize>,
    points: &[(usize, f64, f64)],
    response: &plot::PlotResponse,
    ranges: ((f64, f64), (f64, f64)),
) {
    let anchor_id = response.response.id.with("scatter.brush");
    if response
        .response
        .drag_started_by(egui::PointerButton::Primary)
        && let Some(at) = response.response.interact_pointer_pos()
    {
        let anchor = data_position(response, ranges, response.plot_rect.clamp(at));
        ui.memory_mut(|memory| memory.data.insert_temp(anchor_id, anchor));
    }
    if let Some((ax, ay)) = ui.memory(|memory| memory.data.get_temp::<(f64, f64)>(anchor_id)) {
        let corner = response
            .response
            .interact_pointer_pos()
            .map(|at| data_position(response, ranges, response.plot_rect.clamp(at)));
        if let Some((bx, by)) = corner {
            state.brush = Some([ax, ay, bx, by]);
            if response
                .response
                .drag_stopped_by(egui::PointerButton::Primary)
            {
                ui.memory_mut(|memory| memory.data.remove::<(f64, f64)>(anchor_id));
                let selection = points
                    .iter()
                    .filter(|(_, x, y)| {
                        (ax.min(bx)..=ax.max(bx)).contains(x)
                            && (ay.min(by)..=ay.max(by)).contains(y)
                    })
                    .map(|(row, _, _)| *row)
                    .collect::<Vec<_>>();
                if selection.is_empty() {
                    state.brush = None;
                }
                *members = selection;
            }
        }
        return;
    }

    if response.response.clicked()
        && let Some(at) = response.response.interact_pointer_pos()
    {
        state.brush = None;
        *members = nearest_point(response, points, ranges, at)
            .map(|row| vec![row])
            .unwrap_or_default();
    }
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        clear_selection(state, members);
    }
}

fn paint_hover_card(
    ui: &Ui,
    plan: &PopulationData,
    points: &[(usize, f64, f64)],
    response: &plot::PlotResponse,
    ranges: ((f64, f64), (f64, f64)),
    (x_unit, y_unit): (&str, &str),
    significant_digits: usize,
) {
    let Some(at) = response.response.hover_pos() else {
        return;
    };
    if !response.plot_rect.contains(at) {
        return;
    }
    let Some(row) = nearest_point(response, points, ranges, at) else {
        return;
    };
    let Some((_, x, y)) = points.iter().copied().find(|(index, _, _)| *index == row) else {
        return;
    };
    let position = point_position(response, ranges, x, y);
    let status = match plan.status.get(row) {
        Some(TrialStatus::Failing) => "fails a requirement",
        Some(TrialStatus::Unmeasured) => "not measured",
        Some(TrialStatus::NotEvaluated) => "no applicable requirement",
        _ => "pass",
    };
    let title = plan.trials.get(row).map_or_else(
        || format!("Trial {}", trial_number(row)),
        |trial| trial.label.clone(),
    );
    let color = Tokens::get(ui.ctx()).color.traces[0];
    crate::presentation::point_card(
        ui,
        response.plot_rect,
        position,
        &title,
        color,
        &[
            (
                "x".to_owned(),
                fmt_column_reading(x, x_unit, significant_digits),
            ),
            (
                "y".to_owned(),
                fmt_column_reading(y, y_unit, significant_digits),
            ),
            ("status".to_owned(), status.to_owned()),
        ],
    );
}

// ---------------------------------------------------------------------------
// right panel
// ---------------------------------------------------------------------------

/// Correlation register and the brushed trial list.
pub fn right_panel(
    ui: &mut Ui,
    population: Option<(ResultIdentity, &PopulationData)>,
    state: &mut ScatterSheetState,
    members: &mut Vec<usize>,
    significant_digits: usize,
) {
    section_header(ui, "Correlation", None);
    let Some((result, plan)) = population else {
        crate::presentation::panel_note(
            ui,
            "Correlation appears once a Monte Carlo population is loaded.",
        );
        return;
    };
    // The stage states a requirements refusal once; this panel does not
    // repeat it, and a resolved requirement is not news.
    let Some(pair) = active_pair(plan, state) else {
        crate::presentation::panel_note(ui, "A correlation needs two retained columns.");
        return;
    };
    let (x_column, y_column) = (&plan.columns[pair.x], &plan.columns[pair.y]);
    if !plan.columns_are_paired(x_column, y_column) {
        crate::presentation::panel_note(ui, UNPAIRED_REASON);
        return;
    }
    let points = paired_points(plan, &pair);
    let rows = register_rows(plan, &points, x_column, y_column, significant_digits);
    crate::presentation::stat_table(ui, &rows);

    let selection = members.clone();
    if selection.is_empty() {
        return;
    }
    // The header carries the count and the action that clears the brush, so
    // the table ends the pane flush, with no button standing under it.
    let clear = rspice_ui_kit::panels::section_header_action(
        ui,
        &match selection.len() {
            1 => "1 brushed trial".to_owned(),
            count => format!("{count} brushed trials"),
        },
        "Clear",
        true,
    )
    .on_hover_text("Clear the brushed selection (Esc)")
    .clicked();
    // Every row, at the table's own height: the pane scrolls, not the table.
    brushed_table(
        ui,
        (result, plan),
        &points,
        &selection,
        (x_column, y_column),
        significant_digits,
    );
    if clear {
        clear_selection(state, members);
    }
}

/// A value as a column of the brushed table prints it: the sheet's one
/// spelling, prefix and all, with the unit left to the column's head
/// (`311.7 µ` under `offset (V)`).
fn cell_text(value: f64, unit: &str, significant_digits: usize) -> String {
    let text = fmt_column_reading(value, unit, significant_digits);
    match text.strip_suffix(unit) {
        Some(number) if !unit.is_empty() => number.trim_end().to_owned(),
        _ => text,
    }
}

/// The sheet's tables in its words, for a printed page: the correlation the
/// card states of the two columns drawn, and every trial.
pub fn printed(
    plan: &PopulationData,
    state: &ScatterSheetState,
    significant_digits: usize,
) -> Vec<(String, PrintedTable)> {
    let mut tables = Vec::new();
    if let Some(pair) = active_pair(plan, state) {
        let (x_column, y_column) = (&plan.columns[pair.x], &plan.columns[pair.y]);
        if plan.columns_are_paired(x_column, y_column) {
            let points = paired_points(plan, &pair);
            let rows = register_rows(plan, &points, x_column, y_column, significant_digits);
            tables.push((
                format!("{} against {}", y_column.name, x_column.name),
                printed_card(rows.into_iter().map(|(name, reading, _)| (name, reading))),
            ));
        }
    }
    tables.extend(printed_trials(plan, significant_digits));
    tables
}

/// Every trial of the population, for a printed page: its verdict and what it
/// measured, each value in the unit its head names. The sampled variables
/// stand beside the measurements where the run says which trial drew them, and
/// in a table of their own where it does not.
pub(crate) fn printed_trials(
    plan: &PopulationData,
    significant_digits: usize,
) -> Vec<(String, PrintedTable)> {
    let value = |column: &PopulationColumn, row: usize| {
        column.values.get(row).copied().flatten().map_or_else(
            || "\u{2014}".to_owned(),
            |value| cell_text(value, &column.unit, significant_digits),
        )
    };
    let (beside, apart): (Vec<_>, Vec<_>) = plan
        .columns
        .iter()
        .partition(|column| plan.variables_paired || column.kind == ColumnKind::Measurement);
    let mut tables = Vec::new();
    if !beside.is_empty() && plan.trial_count() > 0 {
        let mut heads = vec!["Trial".to_owned(), "Status".to_owned()];
        heads.extend(beside.iter().map(|column| column_head(column)));
        let rows = plan.trials.iter().enumerate().map(|(row, trial)| {
            let mut cells = vec![
                trial.number.to_string(),
                status_words(plan.status.get(row)).0.to_owned(),
            ];
            cells.extend(beside.iter().map(|column| value(column, row)));
            cells
        });
        tables.push(("Trials".to_owned(), (heads, rows.collect())));
    }
    let samples = apart
        .iter()
        .map(|column| column.values.len())
        .max()
        .unwrap_or(0);
    if samples > 0 {
        let mut heads = vec!["Sample".to_owned()];
        heads.extend(apart.iter().map(|column| column_head(column)));
        let rows = (0..samples).map(|row| {
            let mut cells = vec![(row + 1).to_string()];
            cells.extend(apart.iter().map(|column| value(column, row)));
            cells
        });
        tables.push(("Sampled variables".to_owned(), (heads, rows.collect())));
    }
    tables
}

/// A trial's verdict as the sheets word it, and the tone it is set in.
fn status_words(status: Option<&TrialStatus>) -> (&'static str, Tone) {
    match status {
        Some(TrialStatus::Failing) => ("fail", Tone::Error),
        Some(TrialStatus::Unmeasured) => ("no result", Tone::Caution),
        Some(TrialStatus::NotEvaluated) => ("no requirement", Tone::Neutral),
        _ => ("pass", Tone::Neutral),
    }
}

/// A column's head, its unit in brackets as every other table states one.
fn column_head(column: &PopulationColumn) -> String {
    if column.unit.is_empty() {
        column.name.clone()
    } else {
        format!("{} ({})", column.name, column.unit)
    }
}

/// Every brushed trial: its two values, in the units the heads name, and
/// its verdict, in trial order. The table lists every one, so a brush over
/// a hundred trials lists a hundred.
fn brushed_table(
    ui: &mut Ui,
    (result, plan): (ResultIdentity, &PopulationData),
    points: &[(usize, f64, f64)],
    selection: &[usize],
    (x_column, y_column): (&PopulationColumn, &PopulationColumn),
    significant_digits: usize,
) {
    let mut brushed: Vec<(usize, f64, f64)> = selection
        .iter()
        .filter_map(|row| {
            points
                .binary_search_by_key(row, |(index, ..)| *index)
                .ok()
                .map(|at| points[at])
        })
        .collect();
    brushed.sort_by_key(|(row, ..)| *row);
    brushed.dedup_by_key(|(row, ..)| *row);
    let rows: Vec<BrushedRow> = brushed
        .iter()
        .map(|&(row, x, y)| {
            let trial = plan
                .trials
                .get(row)
                .map_or(trial_number(row), |trial| trial.number);
            let (status, tone) = status_words(plan.status.get(row));
            BrushedRow {
                trial,
                x,
                y,
                text: [
                    trial.to_string(),
                    cell_text(x, &x_column.unit, significant_digits),
                    cell_text(y, &y_column.unit, significant_digits),
                ],
                status,
                tone,
            }
        })
        .collect();
    let heads = [
        "Trial".to_owned(),
        column_head(x_column),
        column_head(y_column),
    ];
    // The details pane's own table: each column as wide as its widest
    // words, the first and last on the pane's inset, so the table runs the
    // pane's width flush to its edges and nothing is cut short.
    let numbers = |index: usize| {
        rows.iter()
            .map(|row| (row.text[index].clone(), true))
            .collect::<Vec<_>>()
    };
    let [trial_head, x_head, y_head] = heads;
    let columns = fitted(
        ui,
        vec![
            Fitting {
                head: trial_head,
                tooltip: Some("Monte Carlo trial".to_owned()),
                align: Align::Right,
                cells: numbers(0),
            },
            Fitting {
                head: x_head,
                tooltip: None,
                align: Align::Right,
                cells: numbers(1),
            },
            Fitting {
                head: y_head,
                tooltip: None,
                align: Align::Right,
                cells: numbers(2),
            },
            Fitting {
                head: "Status".to_owned(),
                tooltip: None,
                align: Align::Left,
                cells: rows
                    .iter()
                    .map(|row| (row.status.to_owned(), false))
                    .collect(),
            },
        ],
    );
    let revision = result.part((
        "brushed",
        &x_column.name,
        &y_column.name,
        selection,
        significant_digits,
    ));
    crate::presentation::with_table_state(ui, "scatter-brushed", |ui, state| {
        DataTable::new("rspice.results.scatter.brushed", &columns, rows.len())
            .state(state)
            .revision(revision)
            .show(ui, |index| {
                let row = &rows[index];
                vec![
                    Cell::number(row.text[0].clone()).sort_by(SortKey::Number(row.trial as f64)),
                    Cell::number(row.text[1].clone()).sort_by(SortKey::Number(row.x)),
                    Cell::number(row.text[2].clone()).sort_by(SortKey::Number(row.y)),
                    Cell::text(row.status).toned(row.tone),
                ]
            });
    });
}

/// One brushed trial as its table row reads it.
struct BrushedRow {
    trial: usize,
    x: f64,
    y: f64,
    /// The trial number and the two values, as printed.
    text: [String; 3],
    status: &'static str,
    tone: Tone,
}

fn register_rows(
    plan: &PopulationData,
    points: &[(usize, f64, f64)],
    x_column: &PopulationColumn,
    y_column: &PopulationColumn,
    significant_digits: usize,
) -> Vec<(&'static str, String, bool)> {
    let xs = points.iter().map(|(_, x, _)| *x).collect::<Vec<_>>();
    let ys = points.iter().map(|(_, _, y)| *y).collect::<Vec<_>>();
    let failing = points
        .iter()
        .filter(|(row, _, _)| plan.status.get(*row) == Some(&TrialStatus::Failing))
        .count();
    let correlation = population::pearson(&xs, &ys);
    let fit = population::least_squares(&xs, &ys);
    let unmeasured = plan.trial_count() - points.len();

    let mut rows = vec![
        (
            "Trials",
            if unmeasured == 0 {
                format!("{} measured \u{b7} {failing} failing", points.len())
            } else {
                format!(
                    "{} measured \u{b7} {failing} failing \u{b7} {unmeasured} without a value",
                    points.len()
                )
            },
            true,
        ),
        (
            "Pearson r",
            correlation.map_or_else(
                || "Not defined \u{2014} a column has no spread".to_owned(),
                |r| {
                    format!(
                        "{} \u{b7} R\u{b2} {}",
                        rspice_ui_kit::plot::fmt_si_signed(r, "", 3),
                        fmt_si_significant(r * r, "", 3)
                    )
                },
            ),
            true,
        ),
        (
            "Fit",
            fit.map_or_else(
                || "Not defined".to_owned(),
                |(slope, intercept)| {
                    // The whole equation, in the axes' letters the rows
                    // around it use: a bare slope and intercept beside one
                    // another cannot be told apart, and the columns' own
                    // names would run the equation past the pane's width.
                    format!(
                        "y = {} \u{b7} x {} {}",
                        fmt_si_significant(
                            slope,
                            &slope_unit(x_column, y_column),
                            significant_digits
                        ),
                        if intercept < 0.0 { "\u{2212}" } else { "+" },
                        fmt_si_significant(intercept.abs(), &y_column.unit, significant_digits)
                    )
                },
            ),
            false,
        ),
        (
            "Mean X",
            register_mean(&xs).map_or_else(
                || "\u{2014}".to_owned(),
                |mean| fmt_column_reading(mean, &x_column.unit, significant_digits),
            ),
            false,
        ),
        (
            "Mean Y",
            register_mean(&ys).map_or_else(
                || "\u{2014}".to_owned(),
                |mean| fmt_column_reading(mean, &y_column.unit, significant_digits),
            ),
            false,
        ),
    ];
    rows.push((
        "Y requirement",
        requirement_row(y_column, &ys, significant_digits),
        false,
    ));
    rows.push((
        "X requirement",
        requirement_row(x_column, &xs, significant_digits),
        false,
    ));
    rows
}

/// The mean of `values` as the register reads it: rounding far below their
/// spread reads as zero, so a population centred on zero has a mean of 0.
fn register_mean(values: &[f64]) -> Option<f64> {
    let mean = population::mean(values)?;
    let (low, high) = values
        .iter()
        .filter(|value| value.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(*value), high.max(*value))
        });
    Some(rspice_results::number_format::snapped_to_spread(
        mean,
        high - low,
    ))
}

/// The unit of a slope, as the two columns state theirs.
fn slope_unit(x_column: &PopulationColumn, y_column: &PopulationColumn) -> String {
    match (y_column.unit.as_str(), x_column.unit.as_str()) {
        ("", "") => String::new(),
        (y, "") => y.to_owned(),
        ("", x) => format!("1/{x}"),
        (y, x) => format!("{y}/{x}"),
    }
}

/// What the register says about one axis' requirement, or about the sampled
/// variable that has none.
fn requirement_row(column: &PopulationColumn, values: &[f64], significant_digits: usize) -> String {
    match column.limit.as_ref() {
        Some(limit) => {
            let beyond = values.iter().filter(|value| !limit.passes(**value)).count();
            format!("{} \u{b7} {beyond} beyond", limit.text)
        }
        None if column.kind == ColumnKind::SampledVariable => population::std_dev(values)
            .map_or_else(
                || "sampled variable".to_owned(),
                |sigma| {
                    format!(
                        "sampled variable \u{b7} std dev {}",
                        fmt_si_significant(sigma, &column.unit, significant_digits)
                    )
                },
            ),
        None => "none".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::{
        analysis_result::AnalysisResult,
        analysis_type::AnalysisType,
        family_measurements::{
            FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements,
        },
        family_metadata::{AnalysisResultFamilyMetadata, MonteCarloVariableMetadata},
        specification::{PreparedSpecification, SpecEntry, SpecPointScope},
    };
    use rspice_ui_kit::raster::HeadlessContext as _;
    fn population_analysis(trials: usize) -> AnalysisResult {
        let samples: Vec<f64> = (0..trials)
            .map(|index| (index as f64 - trials as f64 / 2.0) / (trials as f64 / 2.0))
            .collect();
        let members = samples
            .iter()
            .enumerate()
            .map(|(index, sample)| {
                FamilyMemberMeasurements::new(
                    FamilyMemberId::MonteCarloTrial {
                        index,
                        seed: 0x73a4 + index as u64,
                    },
                    vec![FamilyMeasurementEvidence {
                        unit: None,
                        name: "gain_dc".to_owned(),
                        value: Some(40.0 + 2.0 * sample),
                        passed: true,
                        error: None,
                    }],
                )
            })
            .collect::<Vec<_>>();
        let mean = samples.iter().sum::<f64>() / trials as f64;
        let variance =
            samples.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (trials - 1) as f64;
        AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC", 0.0).with_family_metadata(
            AnalysisResultFamilyMetadata::MonteCarlo {
                seed: 0x73a4,
                runs_requested: trials,
                runs_completed: trials,
                failures: 0,
                all_converged: true,
                variables: vec![MonteCarloVariableMetadata {
                    mean_confidence: None,
                    name: "XBRIDGE.dR".to_owned(),
                    mean,
                    std_dev: variance.sqrt(),
                    min: samples.iter().copied().fold(f64::INFINITY, f64::min),
                    max: samples.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    samples,
                }],
                member_measurements: members,
            },
        )
    }
    /// Every trial prints, with what it measured in the unit its head names;
    /// a sampled variable stands beside the measurements only where the run
    /// says which trial drew it.
    #[test]
    fn every_trial_of_a_population_prints() {
        let (mut plan, state) = fixture(12, None);
        plan.columns[0].unit = "V".to_owned();
        let tables = printed(&plan, &state, 4);
        let (title, (heads, rows)) = tables.last().expect("the trials print");
        assert_eq!(title, "Trials");
        assert_eq!(heads[..2], ["Trial", "Status"]);
        assert_eq!(heads.len(), 2 + plan.columns.len());
        assert!(heads.contains(&column_head(&plan.columns[0])));
        assert_eq!(rows.len(), 12);
        assert!(rows.iter().all(|row| row.len() == heads.len()));
        assert_eq!(rows[11][..2], ["12", "no requirement"]);

        plan.variables_paired = false;
        let tables = printed_trials(&plan, 4);
        let titles: Vec<&str> = tables.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(titles, ["Trials", "Sampled variables"]);
        assert_eq!(tables[1].1.1.len(), 12);
    }

    fn fixture(trials: usize, limit: Option<f64>) -> (PopulationData, ScatterSheetState) {
        let specs = limit
            .map(|min| SpecEntry {
                measurement: "gain_dc".to_owned(),
                expression: String::new(),
                min: Some(min),
                max: None,
                unit: "dB".to_owned(),
                scope: SpecPointScope::AllPoints,
            })
            .into_iter()
            .collect::<Vec<_>>();
        (
            population::build(
                &population_analysis(trials),
                population::PopulationRequirements::Legacy(&specs),
            )
            .expect("a population"),
            ScatterSheetState::default(),
        )
    }
    fn test_limit(min: Option<f64>, max: Option<f64>) -> population::PopulationLimit {
        population::PopulationLimit::from_spec(
            &PreparedSpecification::new(SpecEntry {
                measurement: "test".into(),
                expression: String::new(),
                min,
                max,
                unit: String::new(),
                scope: SpecPointScope::AllPoints,
            })
            .unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn the_default_axes_are_the_measurement_against_its_sampled_cause() {
        let (plan, sheet) = fixture(64, None);
        let pair = active_pair(&plan, &sheet).expect("two columns");

        assert_eq!(plan.columns[pair.x].name, "XBRIDGE.dR");
        assert_eq!(plan.columns[pair.y].name, "gain_dc");
        assert_eq!(plan.columns[pair.x].kind, ColumnKind::SampledVariable);
        assert_eq!(plan.columns[pair.y].kind, ColumnKind::Measurement);
    }
    #[test]
    fn the_register_states_the_correlation_the_fit_and_the_trials_beyond_the_limit() {
        let (plan, sheet) = fixture(101, Some(39.5));
        let pair = active_pair(&plan, &sheet).expect("two columns");
        let points = paired_points(&plan, &pair);
        assert_eq!(points.len(), 101);

        let rows = register_rows(
            &plan,
            &points,
            &plan.columns[pair.x],
            &plan.columns[pair.y],
            4,
        );
        let by_name = |needle: &str| {
            rows.iter()
                .find(|row| row.0 == needle)
                .map(|row| row.1.clone())
                .unwrap_or_else(|| panic!("the register has no {needle} row"))
        };

        assert_eq!(by_name("Trials"), "101 measured \u{b7} 38 failing");
        assert!(
            by_name("Pearson r") == "+1 \u{b7} R\u{b2} 1",
            "{}",
            by_name("Pearson r")
        );
        // gain_dc = 40 + 2·dR, so the slope is 2 dB per unit and the
        // intercept is 40 dB.
        assert_eq!(
            by_name("Fit"),
            "y = 2 dB \u{b7} x + 40 dB",
            "the fit states the equation the reader holds against a datasheet"
        );
        assert_eq!(
            by_name("Y requirement"),
            "\u{2265} 39.5 dB \u{b7} 38 beyond"
        );
        assert!(
            by_name("X requirement").starts_with("sampled variable \u{b7} std dev"),
            "{}",
            by_name("X requirement")
        );
    }

    /// A population centred on zero has a mean of zero, not the rounding its
    /// sum leaves, and a mean that is really there is kept.
    #[test]
    fn a_centred_population_reads_a_mean_of_zero() {
        let centred: Vec<f64> = (0..=100)
            .map(|index| (f64::from(index) - 50.0) / 50.0)
            .collect();
        assert_eq!(register_mean(&centred), Some(0.0));
        let shifted: Vec<f64> = centred.iter().map(|value| value + 1.0e-3).collect();
        let mean = register_mean(&shifted).expect("a mean");
        assert!((mean - 1.0e-3).abs() < 1.0e-12, "{mean}");
    }
    #[test]
    fn a_column_without_spread_reports_no_correlation_rather_than_zero() {
        let (plan, _) = fixture(32, None);
        let flat = PopulationColumn {
            name: "flat".to_owned(),
            kind: ColumnKind::Measurement,
            unit: String::new(),
            values: vec![Some(1.0); plan.trial_count()],
            limit: None,
        };
        let points = (0..plan.trial_count())
            .map(|row| (row, 1.0, row as f64))
            .collect::<Vec<_>>();
        let rows = register_rows(&plan, &points, &flat, &plan.columns[1], 4);
        assert_eq!(
            rows.iter()
                .find(|row| row.0 == "Pearson r")
                .map(|r| r.1.as_str()),
            Some("Not defined \u{2014} a column has no spread")
        );
    }
    #[test]
    fn the_axis_widens_for_a_nearby_bound_and_refuses_a_distant_one() {
        let values: Vec<f64> = (0..101).map(|index| f64::from(index) / 100.0).collect();
        let near = PopulationColumn {
            name: "m".to_owned(),
            kind: ColumnKind::Measurement,
            unit: String::new(),
            values: Vec::new(),
            limit: Some(test_limit(None, Some(1.2))),
        };
        let (_, high) = axis_range(&values, &near);
        assert!(high > 1.2, "the bound at 1.2 is not on the axis: {high}");

        let far = PopulationColumn {
            limit: Some(test_limit(None, Some(50.0))),
            ..near.clone()
        };
        let (_, high) = axis_range(&values, &far);
        assert!(
            high < 2.0,
            "a bound fifty times the span squashed the cloud: {high}"
        );
    }
    #[test]
    fn the_slope_unit_is_the_two_columns_units_divided() {
        let column = |unit: &str| PopulationColumn {
            name: "c".to_owned(),
            kind: ColumnKind::Measurement,
            unit: unit.to_owned(),
            values: Vec::new(),
            limit: None,
        };
        assert_eq!(slope_unit(&column(""), &column("")), "");
        assert_eq!(slope_unit(&column("%"), &column("V")), "V/%");
        assert_eq!(slope_unit(&column(""), &column("V")), "V");
        assert_eq!(slope_unit(&column("%"), &column("")), "1/%");
    }

    /// A brush over thirty trials lists thirty, each once, with its values
    /// at the reader's digits; nothing is cut to a count.
    #[test]
    fn every_brushed_trial_is_listed() {
        fn collect(shape: &egui::Shape, text: &mut String) {
            match shape {
                egui::Shape::Text(value) => {
                    text.push_str(value.galley.text());
                    text.push('\n');
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, text)),
                _ => {}
            }
        }
        let (plan, mut sheet) = fixture(40, None);
        let mut members: Vec<usize> = (0..30).rev().collect();
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut text = String::new();
        for _ in 0..2 {
            let output = ctx.run_headless(
                rspice_ui_kit::raster::display_input(egui::vec2(420.0, 2400.0), 1.0),
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        right_panel(
                            ui,
                            Some((ResultIdentity::fixture(), &plan)),
                            &mut sheet,
                            &mut members,
                            4,
                        );
                    });
                },
            );
            text.clear();
            for shape in &output.shapes {
                collect(&shape.shape, &mut text);
            }
        }
        // One verdict per listed trial, and no word cut short.
        let verdicts = text
            .lines()
            .filter(|line| *line == "no requirement")
            .count();
        assert_eq!(verdicts, 30, "{text}");
        assert!(!text.contains("more"), "{text}");
        assert!(!text.contains('\u{2026}'), "{text}");
    }
}
