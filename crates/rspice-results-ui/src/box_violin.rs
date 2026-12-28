//! BOX / VIOLIN — the shape of a retained population against the requirement
//! that bounds it: a kernel-density body, the quartile box, Tukey or extreme
//! whiskers, the mean, the outliers, and the failing trials as crosses.
//!
//! Two groupings, and the difference between them is what the ordinate means.
//! One measurement is drawn in its own engineering unit. All measurements at
//! once cannot be — they have unrelated units and one- or two-sided bounds —
//! so each is normalized to its own requirement and the limit becomes a
//! single line at zero for every column. That normalization is the sheet's
//! one derived quantity, and both spellings of it are stated in the head.

use egui::Ui;
use rspice_results::number_format::grouped_count;

use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::{self, Axis, InteractionMode, PlotSpec, XScale, fmt_column_reading};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::{Button, SegmentedWidth, segmented, select};

use crate::presentation::well_hint;
use crate::printed::{PrintedTable, printed_card};
use crate::requirement_lines::{self, PlotWithRequirements, RequirementLine};
use crate::strip::{self, LegendChip};
use rspice_results::family_measurements::trial_number;
use rspice_results::population::{
    self, BoxStatistics, ColumnKind, PopulationColumn, PopulationData, PopulationLimit,
    TrialStatus, Whiskers,
};

/// What the reader is told when the run carries no sampled population.
const ABSENT_STATE: &str = "No family distribution in this run — run a Monte Carlo analysis";

/// What the columns are grouped by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BoxGrouping {
    /// Every bounded measurement, normalized to its own requirement.
    #[default]
    AllMeasurements,
    /// One column in its own engineering unit.
    OneMeasurement,
}

/// How a margin is expressed when every measurement shares one ordinate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MarginScale {
    /// Signed distance to the bound, in sample standard deviations.
    /// Three of them is a capability of one.
    #[default]
    Sigma,
    /// The Specs sheet's margin, as a percentage of the requirement.
    Percent,
}

/// Session controls for the box/violin sheet.
#[derive(Debug, Clone)]
pub struct BoxViolinSheetState {
    pub grouping: BoxGrouping,
    pub scale: MarginScale,
    /// Column name, never an ordinal.
    pub measurement: Option<String>,
    pub violin: bool,
    pub whiskers: Whiskers,
    pub outliers: bool,
}

impl Default for BoxViolinSheetState {
    fn default() -> Self {
        Self {
            grouping: BoxGrouping::default(),
            scale: MarginScale::default(),
            measurement: None,
            violin: true,
            whiskers: Whiskers::default(),
            outliers: true,
        }
    }
}

/// One drawn column: the values on the ordinate the grouping chose, and what
/// the head under it says.
struct Column {
    name: String,
    /// Ordinate values in trial order, `None` where the trial had no value.
    values: Vec<Option<f64>>,
    sorted: Vec<f64>,
    statistics: BoxStatistics,
    /// The requirement as it lands on the ordinate this column is drawn on.
    /// A normalized column carries the bound at zero and the original
    /// requirement's own spelling as its text.
    limit: Option<PopulationLimit>,
    measured: usize,
    passing: usize,
    /// Capability is computed in the measured quantity, before any nonlinear
    /// margin projection used to compare columns on a common ordinate.
    capability: Option<f64>,
    unit: String,
    /// Whether the ordinate is a margin rather than the measured quantity.
    normalized: bool,
}

impl Column {
    /// One value on this column's ordinate at the reader's digits. A
    /// normalized ordinate is a count of standard deviations or a percentage,
    /// which the formatter never prefixes: 0.4266 σ, not 426.6 mσ.
    fn format(&self, value: f64, significant_digits: usize) -> String {
        fmt_column_reading(value, &self.unit, significant_digits)
    }

    fn yield_percent(&self) -> Option<f64> {
        (self.limit.is_some() && !self.values.is_empty())
            .then(|| 100.0 * self.passing as f64 / self.values.len() as f64)
    }

    fn limit_text(&self) -> String {
        self.limit
            .as_ref()
            .map_or_else(|| "No requirement".to_owned(), |limit| limit.text.clone())
    }

    /// Each bound and the direction that breaks it.
    fn bounds(&self) -> Vec<(f64, bool)> {
        self.limit.as_ref().map_or_else(Vec::new, |limit| {
            limit
                .min()
                .map(|min| (min, true))
                .into_iter()
                .chain(limit.max().map(|max| (max, false)))
                .collect()
        })
    }
}

/// One box as the sheet draws it.
pub struct DrawnBox {
    pub name: String,
    pub unit: String,
    pub statistics: BoxStatistics,
    /// The values beyond the whiskers, while the sheet shows them.
    pub outliers: Vec<f64>,
    /// The bounds of the requirement, on the box's own scale.
    pub bounds: Vec<f64>,
}

/// The boxes the sheet draws at `sheet`'s settings, or why it draws none.
pub fn drawn_boxes(
    plan: &PopulationData,
    sheet: &BoxViolinSheetState,
) -> Result<Vec<DrawnBox>, &'static str> {
    let columns = drawn_columns(plan, sheet)?;
    Ok(columns
        .into_iter()
        .map(|column| DrawnBox {
            bounds: column.bounds().into_iter().map(|(at, _)| at).collect(),
            outliers: column
                .sorted
                .iter()
                .copied()
                .filter(|value| {
                    sheet.outliers
                        && (*value < column.statistics.whisker_low
                            || *value > column.statistics.whisker_high)
                })
                .collect(),
            name: column.name,
            unit: column.unit,
            statistics: column.statistics,
        })
        .collect())
}

/// Which columns the current grouping draws.
fn drawn_columns(
    plan: &PopulationData,
    sheet: &BoxViolinSheetState,
) -> Result<Vec<Column>, &'static str> {
    match sheet.grouping {
        BoxGrouping::AllMeasurements => {
            let columns = plan
                .columns
                .iter()
                .filter(|column| column.kind == ColumnKind::Measurement && column.limit.is_some())
                .filter_map(|column| normalized_column(column, sheet.scale, sheet.whiskers))
                .collect::<Vec<_>>();
            if columns.is_empty() {
                return Err(
                    "No measurement in this run carries a requirement — a normalized \
                     comparison needs a bound to normalize to",
                );
            }
            Ok(columns)
        }
        BoxGrouping::OneMeasurement => {
            let index = selected_column(plan, sheet)
                .ok_or("This run retains no column with a distribution to draw")?;
            let column = &plan.columns[index];
            Ok(vec![
                engineering_column(column, sheet.whiskers)
                    .ok_or("Fewer than two trials measured this column")?,
            ])
        }
    }
}

/// Which single column the reader selected, or the first that has values.
fn selected_column(plan: &PopulationData, sheet: &BoxViolinSheetState) -> Option<usize> {
    let usable = |index: &usize| {
        plan.columns[*index]
            .values
            .iter()
            .filter(|value| value.is_some())
            .count()
            >= 2
    };
    sheet
        .measurement
        .as_deref()
        .and_then(|name| plan.column_index(name))
        .filter(usable)
        .or_else(|| (0..plan.columns.len()).find(usable))
}

/// One measurement on its own engineering ordinate.
fn engineering_column(column: &PopulationColumn, whiskers: Whiskers) -> Option<Column> {
    let values = column.values.clone();
    let measured = column.measured_values();
    let sorted = population::sorted(&measured);
    let statistics = population::box_statistics(&sorted, whiskers)?;
    let limit = column.limit.as_ref();
    let passing = limit.map_or(measured.len(), |limit| {
        measured
            .iter()
            .filter(|value| limit.passes(**value))
            .count()
    });
    Some(Column {
        name: column.name.clone(),
        values,
        sorted,
        statistics,
        limit: limit.cloned(),
        measured: measured.len(),
        passing,
        capability: limit.and_then(|limit| population::cpk(&measured, limit)),
        unit: column.unit.clone(),
        normalized: false,
    })
}

/// One measurement normalized to its own requirement, so every column shares
/// an ordinate and one limit line at zero.
fn normalized_column(
    column: &PopulationColumn,
    scale: MarginScale,
    whiskers: Whiskers,
) -> Option<Column> {
    let limit = column.limit.as_ref()?;
    let measured = column.measured_values();
    let sigma = population::std_dev(&measured);
    let project = |value: f64| -> Option<f64> {
        match scale {
            MarginScale::Sigma => {
                let sigma = sigma?;
                (sigma > 0.0).then_some(limit.signed_margin(value)? / sigma)
            }
            MarginScale::Percent => limit.margin_percent(value),
        }
    };
    let values = column
        .values
        .iter()
        .map(|value| value.and_then(project))
        .collect::<Vec<_>>();
    let projected = values.iter().copied().flatten().collect::<Vec<_>>();
    let sorted = population::sorted(&projected);
    let statistics = population::box_statistics(&sorted, whiskers)?;
    Some(Column {
        name: column.name.clone(),
        passing: projected.iter().filter(|margin| **margin >= 0.0).count(),
        capability: population::cpk(&measured, limit),
        measured: projected.len(),
        values,
        sorted,
        statistics,
        // Every normalized column is bounded below at zero, and keeps the
        // spelling of the requirement it was normalized to.
        limit: Some(limit.normalized()),
        // The mono face letters σ from Plex Sans, as it does every Greek
        // letter, so the unit is the symbol a datasheet prints.
        unit: match scale {
            MarginScale::Sigma => "\u{3c3}".to_owned(),
            MarginScale::Percent => "%".to_owned(),
        },
        normalized: true,
    })
}

// ---------------------------------------------------------------------------
// the sheet bar
// ---------------------------------------------------------------------------

const GROUP_OPTIONS: [&str; 2] = ["All measurements", "One measurement"];
/// The grouping select: the width of its longer choice.
const GROUP_WIDTH: f32 = 150.0;
/// The measured-column select: the width of a long measurement name.
const MEASUREMENT_WIDTH: f32 = 150.0;

/// The domain controls this sheet owns, drawn left-aligned in the sheet bar:
/// what the columns are, how their margins read, how each column is drawn
/// and whether the requirement is.
///
/// How a column is drawn — its body, its whiskers and the samples beyond
/// them — sits in the Display menu, so the bar keeps one row clear of the
/// Export button at the narrowest window the workspace supports.
pub fn domain_bar(
    ui: &mut Ui,
    population: Option<&PopulationData>,
    state: &mut BoxViolinSheetState,
    show_limits: &mut bool,
) -> bool {
    let Some(plan) = population else {
        return false;
    };
    let sheet = state.clone();
    let options = GROUP_OPTIONS.map(str::to_owned).to_vec();
    let selected = usize::from(sheet.grouping == BoxGrouping::OneMeasurement);
    if let Some(picked) = select(
        ui,
        "rspice.results.box.grouping",
        "Distribution grouping",
        &options[selected],
        &options,
        GROUP_WIDTH,
    ) {
        state.grouping = if picked == 1 {
            BoxGrouping::OneMeasurement
        } else {
            BoxGrouping::AllMeasurements
        };
    }

    match sheet.grouping {
        BoxGrouping::AllMeasurements => {
            let mut scale = usize::from(sheet.scale == MarginScale::Percent);
            if segmented(
                ui,
                "rspice.results.box.scale",
                &["\u{3c3} to limit", "% of limit"],
                &mut scale,
                SegmentedWidth::Natural,
            ) {
                state.scale = if scale == 1 {
                    MarginScale::Percent
                } else {
                    MarginScale::Sigma
                };
            }
        }
        BoxGrouping::OneMeasurement => {
            let names = plan
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            let index = selected_column(plan, &sheet).unwrap_or(0);
            if let Some(picked) = select(
                ui,
                "rspice.results.box.measurement",
                "Measured column",
                names.get(index).map_or("", String::as_str),
                &names,
                MEASUREMENT_WIDTH,
            ) {
                state.measurement = names.get(picked).cloned();
            }
        }
    }

    display_menu(ui, state);

    let limits = *show_limits;
    let response = Button::new("Limits")
        .selected(limits)
        .show(ui)
        .on_hover_text(if limits {
            "Requirement line drawn with the violating side shaded"
        } else {
            "Requirement line hidden"
        });
    if response.clicked() {
        *show_limits = !limits;
    }
    true
}

/// How each column is drawn: a box alone or with its violin, whiskers at
/// 1.5 IQR or the extremes, and the samples beyond them.
fn display_menu(ui: &mut Ui, state: &mut BoxViolinSheetState) {
    let display = Button::new("Display")
        .menu()
        .accessible_label("Display options")
        .show(ui);
    rspice_ui_kit::widgets::menu_popup(&display)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            crate::chrome::bars::bar_label(ui, "Body");
            if ui.radio(!state.violin, "Box").clicked() {
                state.violin = false;
            }
            if ui.radio(state.violin, "Box + violin").clicked() {
                state.violin = true;
            }
            ui.separator();
            crate::chrome::bars::bar_label(ui, "Whiskers");
            if ui
                .radio(state.whiskers == Whiskers::Tukey, "1.5 IQR")
                .clicked()
            {
                state.whiskers = Whiskers::Tukey;
            }
            if ui
                .radio(state.whiskers == Whiskers::Extremes, "Min\u{2013}max")
                .clicked()
            {
                state.whiskers = Whiskers::Extremes;
            }
            ui.separator();
            ui.checkbox(&mut state.outliers, "Outliers")
                .on_hover_text("Samples beyond the whiskers drawn one by one");
        });
}

// ---------------------------------------------------------------------------
// center view
// ---------------------------------------------------------------------------

/// Render the box/violin sheet.
/// `pinned` is the ordinate the reader set in the inspector, if any; the
/// columns' own padded range otherwise.
pub fn show(
    ui: &mut Ui,
    population: Option<&PopulationData>,
    state: &BoxViolinSheetState,
    show_limits: bool,
    pinned: Option<(f64, f64)>,
    cache: &mut plot::DecimationCache,
) -> Option<PlotWithRequirements> {
    let Some(plan) = population else {
        well_hint(ui, ABSENT_STATE);
        return None;
    };
    if let Some(note) = &plan.requirement_note {
        crate::presentation::panel_note(ui, note);
    }
    let sheet = state.clone();
    let columns = match drawn_columns(plan, &sheet) {
        Ok(columns) => columns,
        Err(reason) => {
            well_hint(ui, reason);
            return None;
        }
    };

    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let failing = plan.failing_count();

    let subtitle = match sheet.grouping {
        BoxGrouping::AllMeasurements => format!(
            "{} measurement{} \u{b7} {} trials \u{b7} {} \u{b7} whiskers {}",
            columns.len(),
            if columns.len() == 1 { "" } else { "s" },
            grouped_count(plan.trial_count()),
            match sheet.scale {
                MarginScale::Sigma => "margin to limit in sample \u{3c3}",
                MarginScale::Percent => "margin as % of the requirement",
            },
            whisker_note(sheet.whiskers)
        ),
        BoxGrouping::OneMeasurement => format!(
            "{} \u{b7} {} trials \u{b7} {} \u{b7} whiskers {}",
            columns[0].name,
            grouped_count(plan.trial_count()),
            columns[0].limit_text(),
            whisker_note(sheet.whiskers)
        ),
    };
    // The box in the first trace hue, so the error ink is the only red on
    // the sheet and a failing trial is the only thing that reads as one.
    let mut legend = vec![LegendChip {
        name: "quartile box",
        color: c.traces[0],
        on: true,
        glyph: strip::LegendGlyph::Line,
    }];
    if sheet.violin {
        legend.push(LegendChip {
            name: "kernel density",
            color: c.traces[4 % c.traces.len()],
            on: true,
            glyph: strip::LegendGlyph::Line,
        });
    }
    if failing > 0 {
        legend.push(LegendChip {
            name: "failing trial",
            color: c.err,
            on: true,
            glyph: strip::LegendGlyph::Cross,
        });
    }
    if show_limits {
        legend.push(LegendChip {
            name: "requirement",
            color: c.err,
            on: true,
            glyph: strip::LegendGlyph::Line,
        });
    }
    strip::StripHeader::new("MC", &subtitle, &legend).show(ui);

    let (y0, y1) = pinned.unwrap_or_else(|| ordinate_range(&columns, show_limits, sheet.violin));
    let slots = columns.len() as f64;
    let mut x_axis = Axis::with_ticks(
        0.0,
        slots,
        "",
        &(0..columns.len())
            .map(|slot| slot as f64 + 0.5)
            .collect::<Vec<_>>(),
    );
    for (slot, tick) in x_axis.ticks.iter_mut().enumerate() {
        tick.1 = columns[slot].name.clone();
    }
    let unit = columns[0].unit.clone();
    let accessible = accessible_detail(&columns);
    let mut spec = PlotSpec::new(x_axis, XScale::Linear, Axis::linear(y0, y1, unit.clone()))
        .accessible_name("Population distribution")
        .accessible_detail(&accessible);

    // The bounds drawn across each column's slot, by the measurement they
    // bound: the same ones `PaintedColumns::draw_bounds` paints. With the
    // overlay off there is no requirement line to follow.
    let lines = columns
        .iter()
        .enumerate()
        .filter(|_| show_limits)
        .flat_map(|(slot, column)| {
            column.bounds().into_iter().map(move |(y, _)| {
                (
                    RequirementLine::Horizontal {
                        y,
                        from: slot as f64,
                        to: slot as f64 + 1.0,
                    },
                    column.name.clone(),
                )
            })
        })
        .collect::<Vec<_>>();

    let painted = PaintedColumns {
        columns,
        status: plan.status.clone(),
        violin: sheet.violin,
        outliers: sheet.outliers,
        limits: show_limits,
        colors: ColumnColors {
            body: c.traces[4 % c.traces.len()].gamma_multiply(0.35),
            box_fill: c.traces[0].gamma_multiply(0.30),
            box_stroke: c.traces[0],
            median: c.text,
            mean: c.text,
            whisker: c.text_dim,
            outlier: c.text_faint,
            failing: c.err,
            limit: c.err,
            wash: c.err.gamma_multiply(0.09),
            origin: c.text_faint,
        },
    };
    spec.underlay = Some(Box::new(move |painter, mapper| {
        painted.draw(painter, mapper)
    }));

    // A distribution has no viewport gesture of its own; Select keeps the
    // ordinate the one the register is quoting.
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    let response = plot::show(ui, &spec, cache, None, None);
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

const fn whisker_note(whiskers: Whiskers) -> &'static str {
    match whiskers {
        Whiskers::Tukey => "1.5 IQR",
        Whiskers::Extremes => "min to max",
    }
}

fn accessible_detail(columns: &[Column]) -> String {
    let mut detail = String::new();
    for column in columns {
        let yield_percent = column.yield_percent().map_or_else(
            || "no yield".to_owned(),
            |value| {
                let value = rspice_results::number_format::yield_to_digits(value, 3);
                format!("{value:.1} % yield")
            },
        );
        detail.push_str(&format!(
            "{}: median {:.4}, {yield_percent}. ",
            column.name, column.statistics.median
        ));
    }
    detail
}

/// The ordinate the columns share, padded, taking in every drawn bound and
/// origin and every violin's closed tails.
fn ordinate_range(columns: &[Column], show_limits: bool, violin: bool) -> (f64, f64) {
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for column in columns {
        low = low.min(column.statistics.minimum);
        high = high.max(column.statistics.maximum);
        if show_limits || column.normalized {
            for (bound, _) in column.bounds() {
                low = low.min(bound);
                high = high.max(bound);
            }
        }
        if violin && let Some(profile) = violin_profile(column) {
            if let Some((first, _)) = profile.first() {
                low = low.min(*first);
            }
            if let Some((last, _)) = profile.last() {
                high = high.max(*last);
            }
        }
    }
    if !(low.is_finite() && high.is_finite()) {
        return (0.0, 1.0);
    }
    if (high - low).abs() <= f64::EPSILON * high.abs().max(1.0) {
        let pad = if low == 0.0 { 1.0 } else { low.abs() * 1.0e-3 };
        return (low - pad, high + pad);
    }
    let pad = (high - low) * 0.08;
    (low - pad, high + pad)
}

#[derive(Clone, Copy)]
struct ColumnColors {
    body: egui::Color32,
    box_fill: egui::Color32,
    box_stroke: egui::Color32,
    median: egui::Color32,
    mean: egui::Color32,
    whisker: egui::Color32,
    outlier: egui::Color32,
    failing: egui::Color32,
    limit: egui::Color32,
    wash: egui::Color32,
    /// The zero of a normalized ordinate while the limit overlay is off.
    origin: egui::Color32,
}

struct PaintedColumns {
    columns: Vec<Column>,
    status: Vec<TrialStatus>,
    violin: bool,
    outliers: bool,
    limits: bool,
    colors: ColumnColors,
}

/// How many points the kernel density is evaluated at down one column.
const VIOLIN_STEPS: usize = 96;

/// How far past the extreme samples the density is evaluated, in
/// bandwidths. A Gaussian kernel three bandwidths out is about 1 % of its
/// peak, so the tails close instead of being cut flat.
const VIOLIN_TAIL_BANDWIDTHS: f64 = 3.0;

/// The share of its peak below which a violin's tail is no longer drawn:
/// under half a point wide on the widest column.
const VIOLIN_TAIL_FLOOR: f64 = 0.005;

/// A column's kernel density down the ordinate as `(ordinate, share of
/// peak)`, trimmed to where the outline is still visible so each tail
/// closes to a point inside the plot.
fn violin_profile(column: &Column) -> Option<Vec<(f64, f64)>> {
    let bandwidth = population::silverman_bandwidth(&column.sorted)?;
    let reach = bandwidth * VIOLIN_TAIL_BANDWIDTHS;
    let low = column.statistics.minimum - reach;
    let high = column.statistics.maximum + reach;
    let step = (high - low) / VIOLIN_STEPS as f64;
    if !(step.is_finite() && step > 0.0) {
        return None;
    }
    let densities = (0..=VIOLIN_STEPS)
        .map(|index| {
            let at = low + step * index as f64;
            (
                at,
                population::kernel_density(&column.sorted, bandwidth, at),
            )
        })
        .collect::<Vec<_>>();
    let peak = densities
        .iter()
        .map(|(_, density)| *density)
        .fold(0.0_f64, f64::max);
    if !(peak > 0.0 && peak.is_finite()) {
        return None;
    }
    let visible = |density: &f64| *density >= peak * VIOLIN_TAIL_FLOOR;
    let first = densities.iter().position(|(_, density)| visible(density))?;
    let last = densities
        .iter()
        .rposition(|(_, density)| visible(density))?;
    let span = first.saturating_sub(1)..=(last + 1).min(VIOLIN_STEPS);
    Some(
        densities[span]
            .iter()
            .map(|(at, density)| (*at, density / peak))
            .collect(),
    )
}

/// The widest a single column is drawn, in points. Without it a lone
/// measurement's violin spans the whole well.
const COLUMN_MAX_WIDTH: f32 = 190.0;

impl PaintedColumns {
    fn draw(&self, painter: &egui::Painter, mapper: &plot::PlotMapper) {
        let slot_width = mapper.rect.width() / self.columns.len().max(1) as f32;
        // A single measurement owns the whole well, and a violin drawn at
        // 42 % of it is a wash, not a column. The drawn width is capped so
        // one column reads as a column and many still share the well evenly.
        let drawn = slot_width.min(COLUMN_MAX_WIDTH);
        for (slot, column) in self.columns.iter().enumerate() {
            let centre = mapper.rect.left() + slot_width * (slot as f32 + 0.5);
            // In the normalized grouping the requirement is the origin of
            // the ordinate every column is measured on: with the limit
            // overlay off it stays as a plain zero line, with no wash.
            if self.limits {
                self.draw_bounds(painter, mapper, column, centre, slot_width);
            } else if column.normalized {
                self.draw_origin(painter, mapper, column, centre, slot_width);
            }
            if self.violin {
                self.draw_violin(painter, mapper, column, centre, drawn);
            }
            self.draw_box(painter, mapper, column, centre, drawn);
            self.draw_samples(painter, mapper, column, centre, drawn);
        }
    }

    fn draw_bounds(
        &self,
        painter: &egui::Painter,
        mapper: &plot::PlotMapper,
        column: &Column,
        centre: f32,
        slot_width: f32,
    ) {
        let half = slot_width * 0.5;
        let span = egui::Rangef::new(centre - half, centre + half);
        for (bound, breaks_below) in column.bounds() {
            let y = mapper.y(bound);
            if !mapper.rect.y_range().contains(y) {
                continue;
            }
            // A lower bound is broken from underneath, an upper one from
            // above; the wash covers exactly the side that violates.
            let wash = if breaks_below {
                egui::Rect::from_min_max(
                    egui::pos2(span.min, y),
                    egui::pos2(span.max, mapper.rect.bottom()),
                )
            } else {
                egui::Rect::from_min_max(
                    egui::pos2(span.min, mapper.rect.top()),
                    egui::pos2(span.max, y),
                )
            };
            painter.rect_filled(wash.intersect(mapper.rect), 0.0, self.colors.wash);
            painter.line_segment(
                [egui::pos2(span.min, y), egui::pos2(span.max, y)],
                egui::Stroke::new(1.2, self.colors.limit),
            );
        }
    }

    /// The zero of a normalized column, drawn as a reference line rather
    /// than a requirement while the limit overlay is off.
    fn draw_origin(
        &self,
        painter: &egui::Painter,
        mapper: &plot::PlotMapper,
        column: &Column,
        centre: f32,
        slot_width: f32,
    ) {
        let half = slot_width * 0.5;
        for (bound, _) in column.bounds() {
            let y = mapper.y(bound);
            if mapper.rect.y_range().contains(y) {
                painter.line_segment(
                    [egui::pos2(centre - half, y), egui::pos2(centre + half, y)],
                    egui::Stroke::new(1.0, self.colors.origin),
                );
            }
        }
    }

    fn draw_violin(
        &self,
        painter: &egui::Painter,
        mapper: &plot::PlotMapper,
        column: &Column,
        centre: f32,
        slot_width: f32,
    ) {
        /// Half the width of the antialiased band along the outline.
        const FEATHER: f32 = 0.5;
        let Some(profile) = violin_profile(column) else {
            return;
        };
        let half = slot_width * 0.42;
        // One mesh down the whole profile: a violin is not convex, so it
        // cannot be one `convex_polygon`, and abutting shapes each feather
        // their own edges, which leaves a faint seam at every density step.
        // Each step is four vertices across, a transparent one half a point
        // outside the outline on either side, so only the outline is soft.
        let (body, clear) = (self.colors.body, egui::Color32::TRANSPARENT);
        let mut mesh = egui::Mesh::default();
        for (at, share) in &profile {
            let y = mapper.y(*at);
            let width = half * *share as f32;
            let inner = (width - FEATHER).max(0.0);
            mesh.colored_vertex(egui::pos2(centre - width - FEATHER, y), clear);
            mesh.colored_vertex(egui::pos2(centre - inner, y), body);
            mesh.colored_vertex(egui::pos2(centre + inner, y), body);
            mesh.colored_vertex(egui::pos2(centre + width + FEATHER, y), clear);
        }
        for step in 0..profile.len().saturating_sub(1) {
            let top = (step * 4) as u32;
            let bottom = top + 4;
            for across in 0..3 {
                mesh.add_triangle(top + across, top + across + 1, bottom + across + 1);
                mesh.add_triangle(top + across, bottom + across + 1, bottom + across);
            }
        }
        painter.add(egui::Shape::mesh(mesh));
    }

    fn draw_box(
        &self,
        painter: &egui::Painter,
        mapper: &plot::PlotMapper,
        column: &Column,
        centre: f32,
        slot_width: f32,
    ) {
        let statistics = column.statistics;
        let half = slot_width * 0.14;
        let box_rect = egui::Rect::from_min_max(
            egui::pos2(centre - half, mapper.y(statistics.q3)),
            egui::pos2(centre + half, mapper.y(statistics.q1)),
        );
        painter.rect(
            box_rect,
            0.0,
            self.colors.box_fill,
            egui::Stroke::new(1.0, self.colors.box_stroke),
            egui::StrokeKind::Inside,
        );
        let median_y = mapper.y(statistics.median);
        painter.line_segment(
            [
                egui::pos2(centre - half, median_y),
                egui::pos2(centre + half, median_y),
            ],
            egui::Stroke::new(1.6, self.colors.median),
        );
        // Whiskers, with a cap at each end.
        let whisker = egui::Stroke::new(1.0, self.colors.whisker);
        for (from, to) in [
            (statistics.q3, statistics.whisker_high),
            (statistics.q1, statistics.whisker_low),
        ] {
            painter.line_segment(
                [
                    egui::pos2(centre, mapper.y(from)),
                    egui::pos2(centre, mapper.y(to)),
                ],
                whisker,
            );
            let cap = half * 0.6;
            painter.line_segment(
                [
                    egui::pos2(centre - cap, mapper.y(to)),
                    egui::pos2(centre + cap, mapper.y(to)),
                ],
                whisker,
            );
        }
        // The mean as a diamond, so it is never mistaken for the median.
        let mean_y = mapper.y(statistics.mean);
        let arm = 3.5;
        painter.add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(centre, mean_y - arm),
                egui::pos2(centre + arm, mean_y),
                egui::pos2(centre, mean_y + arm),
                egui::pos2(centre - arm, mean_y),
            ],
            self.colors.mean,
            egui::Stroke::NONE,
        ));
    }

    /// Outliers and failing trials, drawn individually because a summary that
    /// hides the trial nobody can reproduce is not evidence.
    fn draw_samples(
        &self,
        painter: &egui::Painter,
        mapper: &plot::PlotMapper,
        column: &Column,
        centre: f32,
        slot_width: f32,
    ) {
        let statistics = column.statistics;
        for (row, value) in column
            .values
            .iter()
            .enumerate()
            .filter_map(|(row, value)| value.map(|value| (row, value)))
        {
            let failing = self.status.get(row) == Some(&TrialStatus::Failing);
            let outlier = value < statistics.whisker_low || value > statistics.whisker_high;
            if !(failing || self.outliers && outlier) {
                continue;
            }
            let y = mapper.y(value);
            if !mapper.rect.y_range().contains(y) {
                continue;
            }
            // Spread the marks across the slot, so a stack of equal values
            // is countable instead of one dot.
            let offset = slot_width * 0.30 * jitter(row);
            let at = egui::pos2(centre + offset, y);
            if failing {
                let arm = 3.0;
                let stroke = egui::Stroke::new(1.3, self.colors.failing);
                painter.line_segment(
                    [at + egui::vec2(-arm, -arm), at + egui::vec2(arm, arm)],
                    stroke,
                );
                painter.line_segment(
                    [at + egui::vec2(-arm, arm), at + egui::vec2(arm, -arm)],
                    stroke,
                );
            } else {
                painter.circle_stroke(at, 2.0, egui::Stroke::new(1.0, self.colors.outlier));
            }
        }
    }
}

/// Where across its slot a trial's mark sits, from -0.5 to 0.5 of the
/// spread: a hash of the trial, so the marks scatter with no pattern to
/// read, where a stride through the trial index draws diagonal stripes,
/// and each mark stays where it is from frame to frame.
fn jitter(row: usize) -> f32 {
    // SplitMix64's finaliser: every bit of the index reaches the top bits.
    let mut z = (row as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 40) as f32 / (1_u32 << 24) as f32 - 0.5
}

// ---------------------------------------------------------------------------
// right panel
// ---------------------------------------------------------------------------

/// Per-column yield, then the statistics of the column in hand.
pub fn right_panel(
    ui: &mut Ui,
    population: Option<&PopulationData>,
    state: &mut BoxViolinSheetState,
    significant_digits: usize,
) {
    section_header(ui, "Distribution", None);
    let Some(plan) = population else {
        crate::presentation::panel_note(
            ui,
            "Statistics appear once a Monte Carlo population is loaded.",
        );
        return;
    };
    // The stage states a requirements refusal once; this panel does not
    // repeat it, and a resolved requirement is not news.
    let sheet = state.clone();
    let columns = match drawn_columns(plan, &sheet) {
        Ok(columns) => columns,
        Err(reason) => {
            crate::presentation::panel_note(ui, reason);
            return;
        }
    };

    // In the all-measurements grouping the register lists every column's
    // verdict and then details the one in hand. The mockup's rotated matrix
    // head does not fit a 292 pt register, and a column of statistics per
    // measurement would elide to nothing.
    let mut chosen = 0;
    if sheet.grouping == BoxGrouping::AllMeasurements {
        let mut request = None;
        for (slot, column) in columns.iter().enumerate() {
            let selected = sheet
                .measurement
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&column.name));
            if selected {
                chosen = slot;
            }
            let verdict = column.yield_percent().map_or_else(
                || "no requirement".to_owned(),
                |value| {
                    format!(
                        "{value:.2} % \u{b7} {} beyond \u{b7} {} unmeasured",
                        column.measured - column.passing,
                        column.values.len() - column.measured
                    )
                },
            );
            let response = ui.selectable_label(selected, format!("{}  {verdict}", column.name));
            if response.clicked() {
                request = Some(column.name.clone());
            }
        }
        if let Some(name) = request {
            state.measurement = Some(name);
        }
        ui.separator();
    }

    let column = &columns[chosen.min(columns.len() - 1)];
    let rows = statistics_rows(column, plan, significant_digits);
    let responses = crate::presentation::stat_table_responses(ui, &rows);
    // The worst trial's row names it short; the seed that reproduces it is
    // on the row's hover.
    if let Some((response, reproduced)) = rows
        .iter()
        .position(|row| row.0 == WORST_TRIAL)
        .and_then(|index| responses.into_iter().nth(index))
        .zip(worst_trial_reproduced(column, plan))
    {
        response.on_hover_text(reproduced);
    }
}

/// The sheet's tables in its words, for a printed page: the statistics of
/// each column drawn, and every trial.
pub fn printed(
    plan: &PopulationData,
    sheet: &BoxViolinSheetState,
    significant_digits: usize,
) -> Vec<(String, PrintedTable)> {
    let mut tables: Vec<(String, PrintedTable)> = drawn_columns(plan, sheet)
        .unwrap_or_default()
        .iter()
        .map(|column| {
            let rows = statistics_rows(column, plan, significant_digits);
            (
                format!("Distribution of {}", column.name),
                printed_card(rows.into_iter().map(|(name, reading, _)| (name, reading))),
            )
        })
        .collect();
    tables.extend(crate::scatter::printed_trials(plan, significant_digits));
    tables
}

fn statistics_rows(
    column: &Column,
    plan: &PopulationData,
    significant_digits: usize,
) -> Vec<(&'static str, String, bool)> {
    let statistics = column.statistics;
    let value = |value: f64| column.format(value, significant_digits);
    let outliers = column
        .sorted
        .iter()
        .filter(|sample| **sample < statistics.whisker_low || **sample > statistics.whisker_high)
        .count();
    let yield_row = column.yield_percent().map_or_else(
        || "No requirement bounds this column".to_owned(),
        |percent| {
            let percent =
                rspice_results::number_format::yield_to_digits(percent, significant_digits);
            fmt_column_reading(percent, "%", significant_digits)
        },
    );
    // The yield's 95 % Wilson interval: how far the figure can be trusted
    // at this many trials.
    let interval = column
        .yield_percent()
        .and_then(|_| population::wilson_interval(column.passing, column.values.len()))
        .map(|(low, high)| {
            format!(
                "{} to {}",
                fmt_column_reading(low, "", significant_digits),
                fmt_column_reading(high, "%", significant_digits)
            )
        });
    let capability = column.capability;
    let worst = worst_trial(column, plan, significant_digits);

    // The seed in decimal, as the Monte Carlo setup takes it and as every
    // trial's name spells its own.
    let mut run = format!(
        "{} of {} completed \u{b7} seed {}",
        plan.runs_completed, plan.runs_requested, plan.seed
    );
    if plan.failures > 0 {
        run.push_str(&format!(" \u{b7} {} diverged", plan.failures));
    }

    let span = |low: f64, high: f64| format!("{} \u{2026} {}", value(low), value(high));
    let whiskers = span(statistics.whisker_low, statistics.whisker_high);
    // With nothing past the whiskers the range is the whiskers again.
    let range =
        Some(span(statistics.minimum, statistics.maximum)).filter(|range| *range != whiskers);
    let mut rows = vec![
        (
            "Trials",
            format!("{} measured of {}", column.measured, plan.trial_count()),
            true,
        ),
        ("Run", run, false),
        ("Requirement", column.limit_text(), false),
        ("Median", value(statistics.median), true),
        ("Q1", value(statistics.q1), false),
        // Q3 − Q1, with both of them one row up.
        ("Q3", value(statistics.q3), false),
        ("Whiskers", whiskers, false),
        ("Mean", value(statistics.mean), false),
        (
            "Std dev",
            population::std_dev(&column.sorted).map_or_else(|| "\u{2014}".to_owned(), value),
            false,
        ),
    ];
    if let Some(range) = range {
        rows.push(("Range", range, false));
    }
    rows.extend([
        ("Outliers", outliers.to_string(), false),
        ("Yield", yield_row, true),
    ]);
    if let Some(interval) = interval {
        rows.push(("95 % CI (Wilson)", interval, false));
    }
    rows.extend([
        (
            "Cpk",
            capability.map_or_else(
                || "Not defined for this requirement".to_owned(),
                |value| rspice_ui_kit::plot::fmt_column_reading(value, "", significant_digits),
            ),
            false,
        ),
        (
            WORST_TRIAL,
            worst.unwrap_or_else(|| "\u{2014}".to_owned()),
            false,
        ),
    ]);
    rows
}

/// The details row naming the trial furthest into the violating side.
const WORST_TRIAL: &str = "Worst trial";

/// The trial furthest into the violating side and its value, named short
/// (`Trial 1 · −1.280 σ`) so the row keeps one line in the pane.
fn worst_trial(
    column: &Column,
    plan: &PopulationData,
    significant_digits: usize,
) -> Option<String> {
    let (row, value) = worst_row(column)?;
    let name = match plan.trials.get(row) {
        // A seeded trial's full name carries its seed, which the hover holds.
        Some(trial) if trial.seed.is_some() => format!("Trial {}", trial.number),
        Some(trial) => trial.label.clone(),
        None => format!("Trial {}", trial_number(row)),
    };
    Some(format!(
        "{name} \u{b7} {}",
        column.format(value, significant_digits)
    ))
}

/// The worst trial named the way it is reproduced, seed and all, when its
/// short name leaves the seed out.
fn worst_trial_reproduced(column: &Column, plan: &PopulationData) -> Option<String> {
    let (row, _) = worst_row(column)?;
    plan.trials
        .get(row)
        .filter(|trial| trial.seed.is_some())
        .map(|trial| trial.label.clone())
}

/// The row and value of the trial furthest into the violating side.
fn worst_row(column: &Column) -> Option<(usize, f64)> {
    column
        .values
        .iter()
        .enumerate()
        .filter_map(|(row, value)| value.map(|value| (row, value)))
        .min_by(|left, right| {
            // With a requirement, the worst trial is the one with the least
            // margin; without one, the sample furthest from the median.
            let score = |value: f64| {
                column.limit.as_ref().map_or_else(
                    || -(value - column.statistics.median).abs(),
                    |limit| limit.signed_margin(value).unwrap_or(f64::INFINITY),
                )
            };
            score(left.1).total_cmp(&score(right.1))
        })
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
        specification::{SpecEntry, SpecPointScope},
    };
    fn population_analysis(trials: usize) -> AnalysisResult {
        let members = (0..trials)
            .map(|index| {
                let position = (index as f64 - trials as f64 / 2.0) / (trials as f64 / 2.0);
                FamilyMemberMeasurements::new(
                    FamilyMemberId::MonteCarloTrial {
                        index,
                        seed: 0x73a4 + index as u64,
                    },
                    vec![
                        FamilyMeasurementEvidence {
                            unit: None,
                            name: "gain_dc".to_owned(),
                            value: Some(40.0 + 2.0 * position),
                            passed: true,
                            error: None,
                        },
                        FamilyMeasurementEvidence {
                            unit: None,
                            name: "vos".to_owned(),
                            value: Some(60.0 * position),
                            passed: true,
                            error: None,
                        },
                    ],
                )
            })
            .collect::<Vec<_>>();
        let samples: Vec<f64> = (0..trials).map(|index| index as f64).collect();
        AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC", 0.0).with_family_metadata(
            AnalysisResultFamilyMetadata::MonteCarlo {
                seed: 0x73a4,
                runs_requested: trials,
                runs_completed: trials,
                failures: 0,
                all_converged: true,
                variables: vec![MonteCarloVariableMetadata {
                    mean_confidence: None,
                    name: "RGAIN.r".to_owned(),
                    mean: (trials as f64 - 1.0) / 2.0,
                    std_dev: population::std_dev(&samples).expect("a spread"),
                    min: 0.0,
                    max: trials as f64 - 1.0,
                    samples,
                }],
                member_measurements: members,
            },
        )
    }
    fn fixture(trials: usize) -> (AnalysisResult, Vec<SpecEntry>, BoxViolinSheetState) {
        let specs = vec![
            SpecEntry {
                measurement: "gain_dc".to_owned(),
                expression: String::new(),
                min: Some(39.5),
                max: None,
                unit: "dB".to_owned(),
                scope: SpecPointScope::AllPoints,
            },
            SpecEntry {
                measurement: "vos".to_owned(),
                expression: String::new(),
                min: Some(-50.0),
                max: Some(50.0),
                unit: "V".to_owned(),
                scope: SpecPointScope::AllPoints,
            },
        ];
        (
            population_analysis(trials),
            specs,
            BoxViolinSheetState::default(),
        )
    }
    #[test]
    fn population_contract_yield_includes_unmeasured_trials_and_requires_a_bound() {
        let (mut analysis, mut specs, _) = fixture(3);
        if let Some(AnalysisResultFamilyMetadata::MonteCarlo {
            member_measurements,
            ..
        }) = analysis.family_metadata.as_mut()
        {
            member_measurements[0].measurements[0].passed = false;
        }
        specs[0].min = Some(-100.0);
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .unwrap();
        let measured = &plan.columns[plan.column_index("gain_dc").unwrap()];
        let column = engineering_column(measured, Whiskers::Tukey).unwrap();
        assert!((column.yield_percent().unwrap() - 200.0 / 3.0).abs() < 1e-12);
        let rows = statistics_rows(&column, &plan, 4);
        assert!(
            rows.iter()
                .any(|row| row.0 == "Yield" && row.1 == "66.67 %")
        );
        assert!(
            rows.iter()
                .any(|row| row.0 == "95 % CI (Wilson)" && row.1 == "20.77 to 93.85 %")
        );
        specs.clear();
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .unwrap();
        let measured = &plan.columns[plan.column_index("gain_dc").unwrap()];
        assert!(
            engineering_column(measured, Whiskers::Tukey)
                .unwrap()
                .yield_percent()
                .is_none()
        );
    }
    #[test]
    fn population_contract_capability_does_not_change_with_distribution_normalization() {
        let (analysis, specs, _) = fixture(3);
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .unwrap();
        let column = &plan.columns[plan.column_index("vos").unwrap()];
        let raw = engineering_column(column, Whiskers::Tukey).unwrap();
        let normalized = normalized_column(column, MarginScale::Sigma, Whiskers::Tukey).unwrap();
        assert!((raw.capability.unwrap() - 0.25).abs() < 1e-12);
        assert_eq!(normalized.capability, raw.capability);
        assert!(
            statistics_rows(&normalized, &plan, 4)
                .iter()
                .any(|row| row.0 == "Cpk" && row.1 == "0.2500")
        );
    }
    #[test]
    fn the_normalized_grouping_draws_only_the_bounded_measurements() {
        let (analysis, specs, sheet) = fixture(101);
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("two bounded columns");

        assert_eq!(
            columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["gain_dc", "vos"],
            "the sampled variable has no requirement and must not be normalized"
        );
        assert!(
            columns
                .iter()
                .all(|column| column.bounds() == [(0.0, true)])
        );
        assert_eq!(columns[0].unit, "\u{3c3}");
    }
    #[test]
    fn three_sigma_of_margin_lands_at_three_on_the_normalized_ordinate() {
        let (analysis, specs, _) = fixture(1_001);
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let gain = &plan.columns[plan.column_index("gain_dc").expect("the bounded column")];
        let sigma = population::std_dev(&gain.measured_values()).expect("a spread");
        let limit = gain.limit.as_ref().expect("a requirement");

        let normalized =
            normalized_column(gain, MarginScale::Sigma, Whiskers::Tukey).expect("a column");
        let raw = gain.values[0].expect("the first trial measured");
        let expected = limit.signed_margin(raw).expect("a margin") / sigma;
        let drawn = normalized.values[0].expect("the first trial is on the ordinate");
        assert!((drawn - expected).abs() < 1.0e-12, "{drawn} vs {expected}");

        // And the percentage spelling is the Specs sheet's margin.
        let percent =
            normalized_column(gain, MarginScale::Percent, Whiskers::Tukey).expect("a column");
        assert_eq!(percent.values[0], limit.margin_percent(raw));
        assert_eq!(percent.unit, "%");
    }
    #[test]
    fn a_failing_trial_lands_below_zero_and_is_counted() {
        let (analysis, specs, sheet) = fixture(101);
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("two bounded columns");
        let gain = &columns[0];

        assert_eq!(gain.measured, 101);
        assert_eq!(
            gain.measured - gain.passing,
            38,
            "gain_dc = 40 + 2p over p in [-1, 1] leaves every p under -0.25 below 39.5 dB"
        );
        let below = gain
            .values
            .iter()
            .flatten()
            .filter(|margin| **margin < 0.0)
            .count();
        assert_eq!(below, 38);
        let percent = gain.yield_percent().expect("a yield");
        assert!((percent - 100.0 * 63.0 / 101.0).abs() < 1.0e-9, "{percent}");
    }
    #[test]
    fn the_single_grouping_keeps_the_engineering_unit() {
        let (analysis, specs, mut sheet) = fixture(101);
        sheet.grouping = BoxGrouping::OneMeasurement;
        sheet.measurement = Some("vos".to_owned());
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("one column");

        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].name, "vos");
        assert_eq!(columns[0].unit, "V");
        assert_eq!(columns[0].bounds(), [(-50.0, true), (50.0, false)]);
        assert_eq!(columns[0].limit_text(), "\u{2212}50 V \u{2026} 50 V");
    }
    #[test]
    fn a_sampled_variable_is_drawable_and_reports_no_requirement() {
        let (analysis, specs, mut sheet) = fixture(64);
        sheet.grouping = BoxGrouping::OneMeasurement;
        sheet.measurement = Some("RGAIN.r".to_owned());
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("one column");

        assert_eq!(columns[0].name, "RGAIN.r");
        assert_eq!(columns[0].yield_percent(), None);
        let rows = statistics_rows(&columns[0], &plan, 4);
        let by_name = |needle: &str| {
            rows.iter()
                .find(|row| row.0 == needle)
                .map(|row| row.1.clone())
                .unwrap_or_else(|| panic!("no {needle} row"))
        };
        assert_eq!(by_name("Requirement"), "No requirement");
        assert_eq!(by_name("Yield"), "No requirement bounds this column");
        assert_eq!(by_name("Cpk"), "Not defined for this requirement");
    }
    #[test]
    fn the_register_states_the_yield_interval_and_names_the_worst_trial() {
        let (analysis, specs, mut sheet) = fixture(101);
        sheet.grouping = BoxGrouping::OneMeasurement;
        sheet.measurement = Some("gain_dc".to_owned());
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("one column");
        let rows = statistics_rows(&columns[0], &plan, 4);
        let by_name = |needle: &str| {
            rows.iter()
                .find(|row| row.0 == needle)
                .map(|row| row.1.clone())
                .unwrap_or_else(|| panic!("no {needle} row"))
        };

        assert!(
            by_name("95 % CI (Wilson)").ends_with(" %"),
            "{}",
            by_name("95 % CI (Wilson)")
        );
        assert!(
            by_name("Worst trial").starts_with("Trial 1 \u{b7} "),
            "{}",
            by_name("Worst trial")
        );
        assert!(!by_name("Worst trial").contains("seed"));
        assert_eq!(
            worst_trial_reproduced(&columns[0], &plan).as_deref(),
            Some("Trial 1 \u{b7} seed 29604")
        );
        assert!(by_name("Run").ends_with("seed 29604"), "{}", by_name("Run"));
        assert_eq!(by_name("Requirement"), "\u{2265} 39.5 dB");
        assert_eq!(by_name("Trials"), "101 measured of 101");
    }

    /// The column's statistics read at the reader's digits.
    #[test]
    fn a_statistic_in_decibels_reads_to_the_hundredth_at_any_digits() {
        let (analysis, specs, mut sheet) = fixture(101);
        sheet.grouping = BoxGrouping::OneMeasurement;
        sheet.measurement = Some("gain_dc".to_owned());
        let plan = population::build(
            &analysis,
            population::PopulationRequirements::Legacy(&specs),
        )
        .expect("a population");
        let columns = drawn_columns(&plan, &sheet).expect("one column");
        let median = |digits: usize| {
            statistics_rows(&columns[0], &plan, digits)
                .into_iter()
                .find(|row| row.0 == "Median")
                .map(|row| row.1)
                .expect("a median row")
        };
        assert_eq!(median(3), "39.98 dB");
        assert_eq!(median(9), "39.98 dB");
    }
}
