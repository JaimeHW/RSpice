//! Smith chart rendering, its sheet controls and retained trace readouts.

use egui::Ui;
use num_complex::Complex64;
use rspice_results::number_format::typed::FieldUnit;
use rspice_results::result_presentation::ResultPart;
use rspice_results::smith::smith_trace_inks;
use rspice_results::{network_matrix::impedance_from_gamma, waveform::HeldColumn};
use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::{self, Axis, PlotSpec, Trace, XScale, fmt_column_reading};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::{Button, SegmentedWidth, segmented, select};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::circles::{ChartCircle, CircleKind, CirclePlane, TwoPortFigures};
use super::grid::{self, GRID_VALUES, SmithGrid};
use super::state::{ResponseReading, SmithSheetState};
use crate::presentation::{PlotView, complex_readout, frequency_readout, well_hint};
use crate::quantity_field::{QuantityField, RowRefusal, ValuesField};
use crate::strip::{self, LegendChip};

/// One trace the sheet lists, with its cached Γ-plane coordinate columns.
///
/// `index` identifies the trace in the host's inventory and keys its drawing
/// cache; the columns hold the reflection coefficient of every retained
/// point, already read through the pane's Γ/Z/Y reading for a response.
pub struct SmithPlotTrace<'a> {
    pub index: usize,
    pub name: &'a str,
    pub frequencies: HeldColumn,
    pub real: HeldColumn,
    pub imaginary: HeldColumn,
    /// The impedance the coefficient is referred to: a port's retained Z₀
    /// for a reflection term, the pane's Z₀ for a response, and none for a
    /// transmission or mixed-mode term, which cannot claim Z or VSWR.
    pub reference_impedance_ohm: Option<f64>,
    /// Whether the trace is drawn. The legend lists only the traces drawn; a
    /// network term the chart does not draw waits in the bar's term list.
    pub visible: bool,
    /// A response the reader added, which the legend offers to remove.
    pub removable: bool,
    /// Decimation-cache key; it changes whenever the columns' meaning does.
    pub cache_key: ResultPart,
}

/// What one frame of the chart draws: the listed traces, the reader's
/// controls, and the two-port figures and circles at the circles' frequency.
#[derive(Clone, Copy)]
pub struct SmithChart<'a> {
    pub traces: &'a [SmithPlotTrace<'a>],
    pub sheet: &'a SmithSheetState,
    pub figures: Option<&'a TwoPortFigures>,
    pub circles: &'a [ChartCircle],
    pub source: SmithSource,
}

/// What the active analysis gives the chart to read, so an empty chart names
/// the bar control that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmithSource {
    /// A network analysis: its coefficient loci.
    Network,
    /// An AC or harmonic-balance analysis: traces calculated with "+ Trace",
    /// and the run's retained responses through "+ Response" when it kept any.
    Responses { retained: bool },
}

impl SmithSource {
    fn empty_hint(self) -> &'static str {
        match self {
            Self::Network => "This analysis kept no network coefficients",
            Self::Responses { retained: true } => {
                "No traces yet — use + Response to pick a response, or + Trace to plot an expression such as -V(in)/I(Vin)"
            }
            Self::Responses { retained: false } => {
                "No traces yet — use + Trace to plot an expression such as -V(in)/I(Vin)"
            }
        }
    }
}

/// What one frame of the chart reported back, each as the slot of the trace
/// in the chart's list.
pub struct SmithFrame {
    pub plot: plot::PlotResponse,
    /// A legend chip's visibility swatch was clicked.
    pub toggled: Option<usize>,
    /// A legend chip's "Remove" action was chosen.
    pub removed: Option<usize>,
}

/// What the sheet bar offers for the active analysis.
#[derive(Debug, Clone, Copy, Default)]
pub struct SmithBarOffer<'a> {
    /// AC or harmonic-balance responses: the reading, Z₀ and response list.
    pub responses: Option<&'a [String]>,
    /// A network analysis: the terms the chart does not draw, which the bar
    /// offers to add.
    pub terms: Option<&'a [String]>,
    /// A two-port S-parameter analysis: the circle controls.
    pub two_port: bool,
    /// Retained two-port noise parameters: the noise-circle control.
    pub noise: bool,
}

/// Widths of the bar's fields, each with room for the values it usually
/// holds.
const REFERENCE_WIDTH: f32 = 56.0;
const DECIBELS_WIDTH: f32 = 72.0;
const Q_WIDTH: f32 = 60.0;

/// Draw the Smith sheet's domain controls left-aligned in its bar.
///
/// Returns an expression the reader entered for the host to evaluate and
/// add, so a refusal can name the reason before anything is drawn.
pub fn domain_bar(
    ui: &mut Ui,
    sheet: &mut SmithSheetState,
    offer: SmithBarOffer<'_>,
) -> Option<String> {
    let mut refused = RowRefusal::default();
    let mut grid = sheet.settings.grid.index();
    if segmented(
        ui,
        "rspice.results.smith.grid",
        &SmithGrid::OPTIONS,
        &mut grid,
        SegmentedWidth::Natural,
    ) {
        sheet.settings.grid = SmithGrid::from_index(grid);
    }
    ui.add_space(8.0);
    if Button::new("Q")
        .selected(sheet.settings.q_shown)
        .show(ui)
        .on_hover_text("Constant-Q contours: where |X|/R, and so |B|/G, is the same")
        .clicked()
    {
        sheet.settings.q_shown = !sheet.settings.q_shown;
    }
    if sheet.settings.q_shown {
        q_field(ui, sheet, &mut refused);
    }
    if let Some(terms) = offer.terms.filter(|terms| !terms.is_empty()) {
        // A transmission term or a mode conversion, which the chart opens
        // without, or a term the reader took off.
        ui.add_space(8.0);
        let mut options = vec!["+ Term".to_owned()];
        options.extend(terms.iter().cloned());
        if let Some(picked) = select(
            ui,
            "rspice.results.smith.add_term",
            "Add a network term to the Smith chart",
            &options[0],
            &options,
            96.0,
        ) && picked > 0
        {
            let term = &terms[picked - 1];
            if !sheet.settings.toggled.remove(term) {
                sheet.settings.toggled.insert(term.clone());
            }
        }
    }
    let mut submitted = None;
    if let Some(retained) = offer.responses {
        ui.add_space(8.0);
        bar_label(ui, "Read as");
        let mut reading = sheet.settings.reading.index();
        if segmented(
            ui,
            "rspice.results.smith.reading",
            &ResponseReading::OPTIONS,
            &mut reading,
            SegmentedWidth::Natural,
        ) {
            sheet.settings.reading = ResponseReading::from_index(reading);
        }
        reference_field(ui, sheet, &mut refused);
        let addable = retained
            .iter()
            .filter(|name| !sheet.settings.responses.contains(name))
            .cloned()
            .collect::<Vec<_>>();
        if !addable.is_empty() {
            // A retained response, not a trace calculated from the run's
            // signals: "+ Trace" beside it is that.
            let mut options = vec!["+ Response".to_owned()];
            options.extend(addable.iter().cloned());
            if let Some(picked) = select(
                ui,
                "rspice.results.smith.add_trace",
                "Add a retained response to the Smith chart",
                &options[0],
                &options,
                120.0,
            ) && picked > 0
            {
                sheet.settings.responses.push(addable[picked - 1].clone());
            }
        }
        submitted = expression_field(ui, sheet, &mut refused);
    }
    if offer.two_port {
        ui.add_space(8.0);
        let circles = &mut sheet.settings.circles;
        for (label, on, hover) in [
            (
                "STAB",
                &mut circles.stability,
                "Source and load stability circles; ticks face the unstable side",
            ),
            (
                "GA",
                &mut circles.available_gain,
                "Constant available-gain circles on the source plane",
            ),
            (
                "GP",
                &mut circles.power_gain,
                "Constant operating-power-gain circles on the load plane",
            ),
        ] {
            if Button::new(label)
                .selected(*on)
                .show(ui)
                .on_hover_text(hover)
                .clicked()
            {
                *on = !*on;
            }
        }
        if offer.noise
            && Button::new("NF")
                .selected(circles.noise)
                .show(ui)
                .on_hover_text("Constant noise-figure circles on the source plane")
                .clicked()
        {
            circles.noise = !circles.noise;
        }
        if sheet.settings.circles.available_gain || sheet.settings.circles.power_gain {
            let id = "rspice.results.smith.gain_db";
            decibel_field(ui, id, "G", true, sheet, &mut refused);
        }
        if offer.noise && sheet.settings.circles.noise {
            let id = "rspice.results.smith.noise_db";
            decibel_field(ui, id, "NF", false, sheet, &mut refused);
        }
    }
    refused.on_bar(ui);
    submitted
}

fn bar_label(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
    );
}

/// The pane's Z₀ for responses.
fn reference_field(ui: &mut Ui, sheet: &mut SmithSheetState, refused: &mut RowRefusal) {
    bar_label(ui, "Z\u{2080}");
    let output = QuantityField::new(
        egui::Id::new("rspice.results.smith.reference"),
        "Reference impedance",
        Some(sheet.settings.reference_ohm),
        &FieldUnit::new("\u{3a9}"),
        REFERENCE_WIDTH,
    )
    .show(ui, |typed| match typed {
        Some(ohms) if ohms > 0.0 => Ok(()),
        _ => Err("The reference impedance has to be above 0 \u{3a9}.".to_owned()),
    });
    let field = output.response.clone();
    if let Some(Some(ohms)) = refused.note(output) {
        sheet.settings.reference_ohm = ohms;
    }
    field.on_hover_text("Reference impedance the responses are read against");
}

/// "+ Trace": a trace calculated from the run's signals, read onto the
/// chart, as every viewer's add-trace button reads. The field stays open
/// over what was typed until it is entered, or put away with Escape.
fn expression_field(
    ui: &mut Ui,
    sheet: &mut SmithSheetState,
    refused: &mut RowRefusal,
) -> Option<String> {
    let Some(mut text) = sheet.expression_draft.take() else {
        if Button::new(strip::EXPRESSION_ACTION_LABEL)
            .show(ui)
            .on_hover_text(
                "Add a trace calculated from the run's signals, e.g. -V(in)/I(Vin) read as Z",
            )
            .clicked()
        {
            sheet.expression_draft = Some(String::new());
            sheet.expression_error = None;
        }
        return None;
    };
    let field = ui.add(
        egui::TextEdit::singleline(&mut text)
            .id_salt("rspice.results.smith.expression")
            .desired_width(140.0)
            .font(theme::field_mono())
            .hint_text("-V(in)/I(Vin)"),
    );
    if text.is_empty() && !field.has_focus() && !field.lost_focus() {
        field.request_focus();
    }
    if field.changed() {
        sheet.expression_error = None;
    }
    if field.lost_focus() {
        let (escaped, entered) = ui.input(|input| {
            (
                input.key_pressed(egui::Key::Escape),
                input.key_pressed(egui::Key::Enter),
            )
        });
        let typed = text.trim();
        if escaped || typed.is_empty() {
            sheet.expression_error = None;
            return None;
        }
        if entered {
            sheet.expression_error = None;
            return Some(typed.to_owned());
        }
    }
    sheet.expression_draft = Some(text);
    if let Some(error) = &sheet.expression_error {
        refused.say(error, field.rect);
    }
    None
}

/// Gain or noise-figure circle values in dB; empty is the automatic set.
fn decibel_field(
    ui: &mut Ui,
    id: &'static str,
    label: &str,
    gain: bool,
    sheet: &mut SmithSheetState,
    refused: &mut RowRefusal,
) {
    bar_label(ui, label);
    let (values, name, hover) = if gain {
        (
            &mut sheet.settings.gain_db,
            "Gain circle values",
            "Gain circle values in dB; empty draws three below the maximum",
        )
    } else {
        (
            &mut sheet.settings.noise_db,
            "Noise figure circle values",
            "Noise figure circle values in dB; empty draws three above NFmin",
        )
    };
    let output = ValuesField {
        id: egui::Id::new(id),
        label: name,
        values: values.as_slice(),
        unit: &FieldUnit::new("dB"),
        width: DECIBELS_WIDTH,
        hint: "auto",
    }
    .show(ui, |_| Ok(()));
    let field = output.response.clone();
    if let Some(typed) = refused.note(output) {
        *values = typed;
    }
    field.on_hover_text(hover);
    bar_label(ui, "dB");
}

/// The constant-Q contours' values; empty is the automatic set.
fn q_field(ui: &mut Ui, sheet: &mut SmithSheetState, refused: &mut RowRefusal) {
    let output = ValuesField {
        id: egui::Id::new("rspice.results.smith.q"),
        label: "Q values",
        values: &sheet.settings.q_values,
        unit: &FieldUnit::new(""),
        width: Q_WIDTH,
        hint: "1, 2, 5",
    }
    .show(ui, |values| {
        if values.iter().all(|value| *value > 0.0) {
            Ok(())
        } else {
            Err("The Q of a contour has to be above 0.".to_owned())
        }
    });
    let field = output.response.clone();
    if let Some(typed) = refused.note(output) {
        sheet.settings.q_values = typed;
    }
    field.on_hover_text("Q values of the contours; empty draws 1, 2 and 5");
}

/// Each |Q| = q contour: the two arcs through Γ = ±1 centred on ±j/q, each
/// tagged with its value where it passes nearest the chart's centre.
fn paint_q_contours(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    values: &[f64],
    inks: ChartInks,
) {
    let stroke = egui::Stroke::new(1.0, inks.label.gamma_multiply(0.6));
    for &q in values {
        let radius = (1.0 + 1.0 / (q * q)).sqrt();
        for sign in [1.0, -1.0] {
            let center = Complex64::new(0.0, sign / q);
            paint_polyline(
                painter,
                mapper,
                &grid::arc_points(center, radius),
                stroke,
                false,
            );
            let nearest = center - Complex64::new(0.0, sign * radius);
            painter.text(
                egui::pos2(mapper.x(nearest.re), mapper.y(nearest.im)),
                if sign > 0.0 {
                    egui::Align2::CENTER_TOP
                } else {
                    egui::Align2::CENTER_BOTTOM
                },
                format!("Q {q}"),
                theme::mono(tokens::FS_0, FontWeight::Regular),
                inks.label,
            );
        }
    }
}

/// Inks for one frame of the chart, all resolved from the canvas theme so
/// they stand off the well whatever the interface mode beside it.
#[derive(Clone, Copy)]
struct ChartInks {
    grid: egui::Color32,
    admittance: egui::Color32,
    admittance_label: egui::Color32,
    boundary: egui::Color32,
    label: egui::Color32,
    stability: egui::Color32,
    gain: egui::Color32,
    noise: egui::Color32,
    well: egui::Color32,
}

impl ChartInks {
    fn of(tokens: &Tokens, grid: SmithGrid) -> Self {
        let c = tokens.color;
        // The Smith grid is the chart's coordinate system, not background
        // ruling, so it stands a step above the Cartesian grid lines.
        let ruling = c.canvas_text_faint.gamma_multiply(0.42);
        // Loci take the canvas's trace hues from slot 0, and a two-port lists
        // at most its four coefficients, so the circles and the second grid
        // family take slots 4 to 6, which no locus of a two-port uses. Every
        // trace hue stands 4.5:1 off its canvas, so circle tags read too.
        let second_family = c.traces[6];
        Self {
            grid: ruling,
            // Alone, the admittance grid is the chart's grid. Beside the
            // impedance grid it takes its own ink, as on a printed Z-Y chart.
            admittance: if grid == SmithGrid::ImpedanceAdmittance {
                second_family.gamma_multiply(0.32)
            } else {
                ruling
            },
            admittance_label: if grid == SmithGrid::ImpedanceAdmittance {
                second_family
            } else {
                c.canvas_text_faint
            },
            boundary: c.canvas_frame,
            label: c.canvas_text_faint,
            gain: c.traces[4],
            stability: c.traces[5],
            noise: c.canvas_text_dim,
            well: c.canvas_bg,
        }
    }
}

/// Grid labels the chart writes, in Γ coordinates with their text.
fn grid_labels(mode: SmithGrid) -> Vec<(Complex64, String, bool, LabelPlace)> {
    let mut labels = Vec::new();
    let both = mode == SmithGrid::ImpedanceAdmittance;
    let value_text = |value: f64| {
        if value.fract() == 0.0 {
            format!("{value:.0}")
        } else {
            format!("{value}")
        }
    };
    if mode.draws_impedance() {
        for value in GRID_VALUES {
            labels.push((
                grid::real_axis_crossing(value, false),
                value_text(value),
                false,
                LabelPlace::AboveAxis,
            ));
            for sign in [1.0, -1.0] {
                labels.push((
                    grid::rim_crossing(sign * value, false),
                    format!(
                        "{}j{}",
                        if sign < 0.0 { "\u{2212}" } else { "" },
                        value_text(value)
                    ),
                    false,
                    LabelPlace::OutsideRim,
                ));
            }
        }
    }
    if mode.draws_admittance() {
        for value in GRID_VALUES {
            labels.push((
                grid::real_axis_crossing(value, true),
                value_text(value),
                true,
                if both {
                    LabelPlace::BelowAxis
                } else {
                    LabelPlace::AboveAxis
                },
            ));
            // On a Z+Y chart the susceptance arcs meet the rim exactly where
            // the opposite-signed reactance arcs do, so only the impedance
            // grid labels the rim.
            if !both {
                for sign in [1.0, -1.0] {
                    labels.push((
                        grid::rim_crossing(sign * value, true),
                        format!(
                            "{}j{}",
                            if sign < 0.0 { "\u{2212}" } else { "" },
                            value_text(value)
                        ),
                        true,
                        LabelPlace::OutsideRim,
                    ));
                }
            }
        }
    }
    labels
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelPlace {
    AboveAxis,
    BelowAxis,
    OutsideRim,
}

fn paint_polyline(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    points: &[Complex64],
    stroke: egui::Stroke,
    dashed: bool,
) {
    if points.len() < 2 {
        return;
    }
    let screen = points
        .iter()
        .map(|point| egui::pos2(mapper.x(point.re), mapper.y(point.im)))
        .collect::<Vec<_>>();
    if dashed {
        painter.extend(egui::Shape::dashed_line(&screen, stroke, 6.0, 4.0));
    } else {
        painter.add(egui::Shape::line(screen, stroke));
    }
}

fn paint_grid(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    mode: SmithGrid,
    inks: ChartInks,
) {
    let grid_stroke = egui::Stroke::new(1.0, inks.grid);
    let admittance_stroke = egui::Stroke::new(1.0, inks.admittance);
    let family = |circles: &mut dyn Iterator<Item = grid::GridCircle>, stroke| {
        for circle in circles {
            paint_polyline(
                painter,
                mapper,
                &grid::arc_points(circle.center, circle.radius),
                stroke,
                false,
            );
        }
    };
    if mode.draws_admittance() {
        family(
            &mut GRID_VALUES
                .iter()
                .map(|value| grid::conductance_circle(*value)),
            admittance_stroke,
        );
        family(
            &mut GRID_VALUES
                .iter()
                .flat_map(|value| [*value, -*value])
                .map(grid::susceptance_circle),
            admittance_stroke,
        );
    }
    if mode.draws_impedance() {
        family(
            &mut GRID_VALUES
                .iter()
                .map(|value| grid::resistance_circle(*value)),
            grid_stroke,
        );
        family(
            &mut GRID_VALUES
                .iter()
                .flat_map(|value| [*value, -*value])
                .map(grid::reactance_circle),
            grid_stroke,
        );
    }
    let center = egui::pos2(mapper.x(0.0), mapper.y(0.0));
    let unit = (mapper.x(1.0) - mapper.x(0.0)).abs();
    painter.hline(
        egui::Rangef::new(mapper.x(-1.0), mapper.x(1.0)),
        center.y,
        grid_stroke,
    );
    painter.circle_stroke(center, unit, egui::Stroke::new(1.2, inks.boundary));

    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    for (gamma, text, admittance, place) in grid_labels(mode) {
        let color = if admittance {
            inks.admittance_label
        } else {
            inks.label
        };
        let at = egui::pos2(mapper.x(gamma.re), mapper.y(gamma.im));
        let (position, align) = match place {
            LabelPlace::AboveAxis => (at + egui::vec2(2.0, -1.0), egui::Align2::LEFT_BOTTOM),
            LabelPlace::BelowAxis => (at + egui::vec2(2.0, 1.0), egui::Align2::LEFT_TOP),
            LabelPlace::OutsideRim => {
                let outward = egui::vec2(gamma.re as f32, -gamma.im as f32);
                (at + outward * 11.0, egui::Align2::CENTER_CENTER)
            }
        };
        painter.text(position, align, text, font.clone(), color);
    }
}

/// A circle on the chart: its in-disc arc, a tag at the arc's middle and,
/// for a stability circle, short ticks facing the unstable side.
fn paint_circle(
    painter: &egui::Painter,
    mapper: &plot::PlotMapper,
    circle: &ChartCircle,
    inks: ChartInks,
) {
    let color = match circle.kind {
        CircleKind::Stability { .. } => inks.stability,
        CircleKind::AvailableGain { .. } | CircleKind::PowerGain { .. } => inks.gain,
        CircleKind::NoiseFigure { .. } => inks.noise,
    };
    let center = circle.circle.center;
    let radius = circle.circle.radius;
    let points = grid::arc_points(center, radius);
    if points.len() < 2 {
        return;
    }
    // The source plane is dashed and the load plane solid, so a source
    // circle never reads as a load circle of the same colour.
    let dashed = circle.plane == CirclePlane::Source;
    paint_polyline(
        painter,
        mapper,
        &points,
        egui::Stroke::new(1.4, color),
        dashed,
    );
    let screen = |point: Complex64| egui::pos2(mapper.x(point.re), mapper.y(point.im));
    if let CircleKind::Stability { stable_inside } = circle.kind {
        // Ticks every ~14 px of arc, pointing into the unstable region.
        let unit = f64::from((mapper.x(1.0) - mapper.x(0.0)).abs());
        let stride = ((14.0 / (radius * unit)) / (std::f64::consts::TAU / 256.0))
            .ceil()
            .max(1.0) as usize;
        for point in points.iter().step_by(stride) {
            let outward = (point - center) / radius;
            let toward_unstable = if stable_inside { outward } else { -outward };
            let from = screen(*point);
            let tip =
                from + egui::vec2(toward_unstable.re as f32, -toward_unstable.im as f32) * 5.0;
            painter.line_segment([from, tip], egui::Stroke::new(1.0, color));
        }
    }
    // The tag sits on a patch of the well so grid lines and other circles
    // crossing it do not break the text up.
    let middle = points[points.len() / 2];
    let galley = painter.layout_no_wrap(
        circle.tag(),
        theme::mono(tokens::FS_0, FontWeight::Regular),
        color,
    );
    let tag = egui::Align2::LEFT_BOTTOM
        .anchor_size(screen(middle) + egui::vec2(3.0, -3.0), galley.size());
    painter.rect_filled(tag.expand(1.5), 2.0, inks.well);
    painter.galley(tag.min, galley, color);
}

/// Admittance (conductance, susceptance) in siemens from a reflection
/// coefficient referred to `z0`: Y = (1/Z₀)(1 − Γ)/(1 + Γ).
fn admittance_from_gamma(gamma_re: f64, gamma_im: f64, z0: f64) -> Option<(f64, f64)> {
    impedance_from_gamma(-gamma_re, -gamma_im, z0)
        .map(|(resistance, reactance)| (resistance / (z0 * z0), reactance / (z0 * z0)))
}

/// The readout rows for one sample: frequency, Γ, then Z and/or Y as the
/// grid reads, and VSWR, when the trace has a reference impedance.
fn sample_rows(
    trace: &SmithPlotTrace<'_>,
    index: usize,
    grid: SmithGrid,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) -> Vec<crate::presentation::CardRow> {
    let gamma_re = trace.real[index];
    let gamma_im = trace.imaginary[index];
    let frequency = trace.frequencies.get(index).copied().unwrap_or(0.0);
    let mag = gamma_re.hypot(gamma_im);
    let phase = gamma_im.atan2(gamma_re);
    let mut rows = vec![
        (
            "f".to_owned(),
            frequency_readout(quantity_policy, frequency, digits),
        ),
        (
            "Γ".to_owned(),
            crate::presentation::polar_readout(quantity_policy, mag, "", phase, digits),
        ),
    ];
    let Some(reference) = trace.reference_impedance_ohm else {
        rows.push(("Readout".to_owned(), "complex coefficient only".to_owned()));
        return rows;
    };
    rows.push(("Z₀".to_owned(), fmt_column_reading(reference, "Ω", digits)));
    if grid.draws_impedance() {
        rows.push((
            "Z".to_owned(),
            impedance_from_gamma(gamma_re, gamma_im, reference).map_or_else(
                || "open".to_owned(),
                |(resistance, reactance)| impedance_readout(resistance, reactance, digits),
            ),
        ));
    }
    if grid.draws_admittance() {
        rows.push((
            "Y".to_owned(),
            admittance_from_gamma(gamma_re, gamma_im, reference).map_or_else(
                || "short".to_owned(),
                |(conductance, susceptance)| complex_readout(conductance, susceptance, "S", digits),
            ),
        ));
    }
    rows.push(("VSWR".to_owned(), vswr_text(mag, digits)));
    rows
}

/// A VSWR as a ratio, "1.500 : 1", the same on the hover card and the panel.
fn vswr_text(magnitude: f64, digits: usize) -> String {
    if magnitude < 1.0 {
        format!(
            "{} : 1",
            fmt_column_reading((1.0 + magnitude) / (1.0 - magnitude), "", digits)
        )
    } else {
        "∞".to_owned()
    }
}

/// Draw the listed loci, the grid and the circles, and update only the
/// sheet's local view and markers. A click on a locus point puts a marker
/// there, after the others; a click on a marker takes it away. The host
/// owns source qualification and cache invalidation. Readouts use the
/// reader's `significant_digits`.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    chart: &SmithChart<'_>,
    view: &mut PlotView,
    markers: &mut Vec<(usize, usize)>,
    cache: &mut plot::DecimationCache,
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
    kind_tag: &str,
) -> Option<SmithFrame> {
    let SmithChart {
        traces,
        sheet,
        figures,
        circles,
        source,
    } = *chart;
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    if traces.is_empty() && figures.is_none() && sheet.settings.responses.is_empty() {
        well_hint(ui, source.empty_hint());
        return None;
    }
    let (x0, x1) = view.x.unwrap_or((-1.12, 1.12));
    let (y0, y1) = view.y.unwrap_or((-1.12, 1.12));
    // A locus drawn but wholly outside the view says so in its chip, so the
    // legend never lists a curve the chart is not showing.
    let names = traces
        .iter()
        .map(|prepared| {
            let shown = (0..prepared.real.len()).any(|index| {
                let (re, im) = (prepared.real[index], prepared.imaginary[index]);
                (x0..=x1).contains(&re) && (y0..=y1).contains(&im)
            });
            if prepared.visible && !shown {
                format!("{} (out of view)", prepared.name)
            } else {
                prepared.name.to_owned()
            }
        })
        .collect::<Vec<_>>();
    let inks = drawn_inks(traces, &c.traces);
    let (chip_slots, legend) = legend_chips(&names, &inks);
    let ink = |slot: usize| inks[slot].unwrap_or(c.text_faint);
    let mut references = traces
        .iter()
        .filter(|prepared| prepared.visible)
        .filter_map(|prepared| prepared.reference_impedance_ohm)
        .collect::<Vec<_>>();
    references.sort_by(f64::total_cmp);
    references.dedup_by(|left, right| left.to_bits() == right.to_bits());
    let mut subtitle = match references.as_slice() {
        [reference] => format!("Z₀ = {reference} Ω"),
        [] => "Coefficient loci".to_owned(),
        _ => "Per-port retained Z₀".to_owned(),
    };
    if let Some(figures) = figures
        && !circles.is_empty()
    {
        subtitle.push_str(&format!(
            " · circles at {}",
            frequency_readout(quantity_policy, figures.frequency, significant_digits)
        ));
    }
    // Every locus can be taken off: a network term goes back to the bar's
    // list, and a response the reader added is dropped.
    let header = strip::StripHeader::new(kind_tag, &subtitle, &legend)
        .removable_from(0)
        .show(ui);

    let drawn = traces
        .iter()
        .filter(|prepared| prepared.visible)
        .collect::<Vec<_>>();
    let accessible_detail = format!(
        "{} visible loci with {} retained samples; {} with a reference impedance; {} circles",
        drawn.len(),
        drawn
            .iter()
            .map(|prepared| prepared.real.len())
            .sum::<usize>(),
        drawn
            .iter()
            .filter(|prepared| prepared.reference_impedance_ohm.is_some())
            .count(),
        circles.len()
    );
    let mut spec = PlotSpec::new(
        Axis::linear(x0, x1, "Re Γ"),
        XScale::Linear,
        Axis::linear(y0, y1, "Im Γ"),
    )
    .accessible_name("Smith chart")
    .pinch_zooms_both_axes()
    .accessible_detail(&accessible_detail)
    .without_x_axis_chrome()
    .without_frame();
    // The chart is read on its own grid, as a printed Smith chart is: no
    // Cartesian ticks, units, axis lines or tick gutter around the disc.
    spec.x.ticks.clear();
    spec.y.ticks.clear();
    spec.x.unit.clear();
    spec.y.unit.clear();
    spec.left_margin = 12.0;
    for (slot, prepared) in traces.iter().enumerate() {
        if !prepared.visible {
            continue;
        }
        spec.traces.push(
            // Re Γ is a coordinate, not an ordering: the locus crosses the
            // same abscissa on the way out and on the way back.
            Trace::new(&prepared.real, &prepared.imaginary, ink(slot))
                .parametric()
                .cache_key(prepared.cache_key),
        );
    }

    let inks = ChartInks::of(&t, sheet.settings.grid);
    let mode = sheet.settings.grid;
    let q_contours = sheet.settings.q_contours();
    spec.underlay = Some(Box::new(move |painter, mapper| {
        paint_grid(painter, mapper, mode, inks);
        paint_q_contours(painter, mapper, &q_contours, inks);
        for circle in circles {
            paint_circle(painter, mapper, circle, inks);
        }
    }));

    // Region sized so the INNER plot area is square — the chart's circle
    // grid and the Γ loci must share one scale.
    let avail = ui.available_rect_before_wrap();
    let rect = plot::square_outer_rect(avail, &spec);
    let mut plot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );

    let response = plot::show(&mut plot_ui, &spec, cache, None, None);
    if response.view.any() {
        let change = crate::presentation::square_xy_view_change((x0, x1), (y0, y1), response.view);
        view.apply(&change);
    }
    if traces.is_empty() {
        let hint = if sheet.settings.responses.is_empty() {
            "Add a retained response, or a calculated trace such as -V(in)/I(Vin)"
        } else {
            "None of the listed responses evaluates on this analysis"
        };
        plot_ui.painter().text(
            response.plot_rect.center_top() + egui::vec2(0.0, 12.0),
            egui::Align2::CENTER_TOP,
            hint,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            c.canvas_text_dim,
        );
    }

    // Interactive readout: nearest locus point on hover, click to pin a
    // marker. The chart space is the complex-coefficient plane.
    let ranges = ((x0, x1), (y0, y1));
    let mut hovered: Option<(usize, usize)> = None;
    if let Some(pointer) = response.response.hover_pos()
        && response.plot_rect.contains(pointer)
    {
        let mut best = 14.0f32 * 14.0;
        for (slot, prepared) in traces.iter().enumerate() {
            if !prepared.visible {
                continue;
            }
            let (re, im) = (&prepared.real, &prepared.imaginary);
            for i in 0..re.len() {
                if !(re[i].is_finite() && im[i].is_finite()) {
                    continue;
                }
                let pos = crate::presentation::xy_screen_pos(
                    response.plot_rect,
                    (re[i], im[i]),
                    ranges.0,
                    ranges.1,
                );
                let d2 = pos.distance_sq(pointer);
                if d2 < best {
                    best = d2;
                    hovered = Some((slot, i));
                }
            }
        }
    }

    if response.response.clicked()
        && let Some(hit) = hovered
    {
        match markers.iter().position(|marker| *marker == hit) {
            Some(at) => {
                markers.remove(at);
            }
            None => markers.push(hit),
        }
    }

    let painter = plot_ui.painter();
    for (number, &(slot, i)) in markers.iter().enumerate() {
        let Some(prepared) = traces
            .get(slot)
            .filter(|prepared| prepared.visible && i < prepared.real.len())
        else {
            continue;
        };
        let pos = crate::presentation::xy_screen_pos(
            response.plot_rect,
            (prepared.real[i], prepared.imaginary[i]),
            ranges.0,
            ranges.1,
        );
        let color = ink(slot);
        painter.circle_filled(pos, 3.0, color);
        painter.circle_stroke(pos, 6.0, egui::Stroke::new(1.8, color));
        painter.text(
            pos + egui::vec2(7.0, -7.0),
            egui::Align2::LEFT_BOTTOM,
            format!("m{}", number + 1),
            theme::mono(tokens::FS_0, FontWeight::SemiBold),
            color,
        );
    }
    // The pinned marker reads out in the side panel; the card is for the
    // point under the pointer, so it never covers the circles for good.
    if let Some((slot, i)) = hovered {
        let prepared = &traces[slot];
        let pos = crate::presentation::xy_screen_pos(
            response.plot_rect,
            (prepared.real[i], prepared.imaginary[i]),
            ranges.0,
            ranges.1,
        );
        painter.circle_stroke(pos, 4.0, egui::Stroke::new(1.5, c.canvas_cursor_a));
        crate::presentation::point_card(
            &plot_ui,
            response.plot_rect,
            pos,
            prepared.name,
            ink(slot),
            &sample_rows(
                prepared,
                i,
                sheet.settings.grid,
                quantity_policy,
                significant_digits,
            ),
        );
    }
    // A chip stands for the trace in its slot. Its swatch hides the trace;
    // a click on its name selects nothing on this chart.
    let slot_of = |chip: Option<usize>| chip.and_then(|chip| chip_slots.get(chip).copied());
    Some(SmithFrame {
        plot: response,
        toggled: slot_of(header.legend_visibility_clicked),
        removed: slot_of(header.legend_removed),
    })
}

/// The ink each trace is drawn in, by [`smith_trace_inks`]: the terms the
/// chart opens with keep the first colours, so none changes colour when
/// another is added or taken off, and every other trace drawn takes the next.
/// A trace the chart does not draw has none.
fn drawn_inks(
    traces: &[SmithPlotTrace<'_>],
    palette: &[egui::Color32],
) -> Vec<Option<egui::Color32>> {
    smith_trace_inks(traces.iter().map(|trace| (trace.name, trace.visible)))
        .into_iter()
        .map(|ink| ink.map(|ink| palette[ink % palette.len()]))
        .collect()
}

/// The legend: a chip for each trace the chart draws, by its name in `names`
/// and in its ink from `inks`, and the slot of the trace each chip stands
/// for. A trace not drawn has no chip.
fn legend_chips<'a>(
    names: &'a [String],
    inks: &[Option<egui::Color32>],
) -> (Vec<usize>, Vec<LegendChip<'a>>) {
    names
        .iter()
        .zip(inks)
        .enumerate()
        .filter_map(|(slot, (name, ink))| {
            ink.map(|color| {
                (
                    slot,
                    LegendChip {
                        name,
                        color,
                        on: true,
                        glyph: strip::LegendGlyph::Line,
                    },
                )
            })
        })
        .unzip()
}

/// The markers' traces and samples, and the two-port figures at the
/// circles' frequency, at the reader's `significant_digits`.
pub fn right_panel(
    ui: &mut Ui,
    chart: &SmithChart<'_>,
    markers: &[(usize, usize)],
    quantity_policy: &QuantityPresentationPolicy,
    significant_digits: usize,
) {
    let SmithChart {
        traces,
        sheet,
        figures,
        circles,
        ..
    } = *chart;
    let grid = sheet.settings.grid;
    let digits = significant_digits;
    section_header(ui, "Smith", None);
    let marked = markers
        .iter()
        .enumerate()
        .filter_map(|(number, &(slot, index))| {
            traces
                .get(slot)
                .filter(|trace| trace.visible && index < trace.real.len())
                .map(|trace| (number + 1, trace, index))
        })
        .collect::<Vec<_>>();
    let Some(trace) = marked
        .first()
        .map(|(_, trace, _)| *trace)
        .or_else(|| traces.iter().find(|trace| trace.visible))
    else {
        crate::presentation::panel_note(ui, "Trace metrics appear once a complex trace is drawn.");
        two_port_rows(ui, figures, circles, quantity_policy, digits);
        return;
    };
    let frequencies = &trace.frequencies;
    let maximum_gamma = (0..trace.real.len())
        .map(|index| trace.real[index].hypot(trace.imaginary[index]))
        .filter(|value| value.is_finite())
        .max_by(f64::total_cmp);
    // The chart has no frequency axis, so the sweep states itself; a locus
    // with no reference impedance has no VSWR for the reader to read.
    let mut rows = vec![
        ("Trace", trace.name.to_owned(), true),
        (
            "Sweep",
            match (frequencies.first(), frequencies.last()) {
                (Some(a), Some(b)) => format!(
                    "{} – {}",
                    frequency_readout(quantity_policy, *a, digits),
                    frequency_readout(quantity_policy, *b, digits)
                ),
                _ => "—".to_owned(),
            },
            false,
        ),
    ];
    if let Some(reference) = trace.reference_impedance_ohm {
        rows.push(("Z₀", fmt_column_reading(reference, "Ω", digits), false));
    }
    if let Some(value) = maximum_gamma {
        rows.push(("|Γ| max", fmt_column_reading(value, "", digits), true));
        if trace.reference_impedance_ohm.is_some() {
            rows.push(("Max VSWR", vswr_text(value, digits), false));
        }
    }
    crate::presentation::stat_table(ui, &rows);
    let point = |trace: &SmithPlotTrace<'_>, index: usize| {
        (
            Complex64::new(trace.real[index], trace.imaginary[index]),
            trace.frequencies.get(index).copied().unwrap_or(0.0),
        )
    };
    let first = marked.first().map(|(_, trace, index)| point(trace, *index));
    // A marker reads at the trace's resolution, as ADS's marker readout
    // does, each value on one line; the reader's setting can only lower it.
    let marker_digits = digits.min(MARKER_DIGITS);
    for &(number, trace, index) in &marked {
        // A marker on another locus than m1's names it.
        let heading = if trace.name == marked[0].1.name {
            format!("Marker m{number}")
        } else {
            format!("Marker m{number} · {}", trace.name)
        };
        section_header(ui, &heading, None);
        let (gamma, frequency) = point(trace, index);
        let mut rows = sample_rows(trace, index, grid, quantity_policy, marker_digits);
        // The trace's Z₀ heads the panel already; the hover card keeps it
        // because it stands alone.
        rows.retain(|(key, _)| key != "Z₀");
        if let Some(reference) = trace.reference_impedance_ohm {
            rows.extend(markers::match_rows(gamma, marker_digits));
            rows.extend(markers::element_rows(
                gamma,
                reference,
                frequency,
                marker_digits,
            ));
        }
        if number > 1
            && let Some(first) = first
        {
            rows.extend(markers::delta_rows(
                (gamma, frequency),
                first,
                quantity_policy,
                marker_digits,
            ));
        }
        let table = rows
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone(), false))
            .collect::<Vec<_>>();
        crate::presentation::stat_table(ui, &table);
    }
    two_port_rows(ui, figures, circles, quantity_policy, digits);
}

/// The significant digits a marker's readout carries.
const MARKER_DIGITS: usize = 4;

/// K, μ, μ′, the maximum gain, the noise parameters and the stability
/// circles at the circles' frequency.
fn two_port_rows(
    ui: &mut Ui,
    figures: Option<&TwoPortFigures>,
    circles: &[ChartCircle],
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) {
    let Some(figures) = figures else {
        return;
    };
    section_header(ui, "Two-port", None);
    let device = figures.scattering;
    let mut rows = vec![
        (
            "At",
            frequency_readout(quantity_policy, figures.frequency, digits),
            false,
        ),
        (
            "K",
            fmt_column_reading(device.rollett_k(), "", digits),
            false,
        ),
        ("μ", fmt_column_reading(device.mu_load(), "", digits), false),
        (
            "μ′",
            fmt_column_reading(device.mu_source(), "", digits),
            false,
        ),
        (
            "Stability",
            if device.is_unconditionally_stable() {
                "unconditional".to_owned()
            } else {
                "potentially unstable".to_owned()
            },
            true,
        ),
    ];
    if let Some((label, value)) = figures.maximum_gain_text(digits) {
        rows.push((label, value, false));
    }
    if let Some(noise) = figures.noise {
        rows.push((
            "NFmin",
            fmt_column_reading(10.0 * noise.minimum_noise_factor.log10(), "dB", digits),
            false,
        ));
        rows.push((
            "Rn",
            fmt_column_reading(noise.noise_resistance_ohm, "Ω", digits),
            false,
        ));
        rows.push((
            "Γopt",
            crate::presentation::polar_readout(
                quantity_policy,
                noise.optimum_source_reflection.norm(),
                "",
                noise.optimum_source_reflection.arg(),
                digits,
            ),
            false,
        ));
    }
    let mut circle_rows = Vec::new();
    for circle in circles {
        let CircleKind::Stability { stable_inside } = circle.kind else {
            continue;
        };
        let [centre, radius, side] = match circle.plane {
            CirclePlane::Source => ["Source centre", "Source radius", "Source stable"],
            CirclePlane::Load => ["Load centre", "Load radius", "Load stable"],
        };
        circle_rows.push((
            centre,
            crate::presentation::polar_readout(
                quantity_policy,
                circle.circle.center.norm(),
                "",
                circle.circle.center.arg(),
                digits,
            ),
            false,
        ));
        circle_rows.push((
            radius,
            fmt_column_reading(circle.circle.radius, "", digits),
            false,
        ));
        circle_rows.push((
            side,
            if stable_inside { "inside" } else { "outside" }.to_owned(),
            false,
        ));
    }
    rows.extend(circle_rows);
    crate::presentation::stat_table(ui, &rows);
}

/// `R ± jX` at the reader's significant digits: `50.12 Ω + j12.35 Ω`.
fn impedance_readout(resistance: f64, reactance: f64, significant_digits: usize) -> String {
    complex_readout(resistance, reactance, "Ω", significant_digits)
}

mod markers;

#[cfg(test)]
mod tests;
