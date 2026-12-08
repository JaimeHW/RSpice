//! The selected sources' waveforms, drawn on one time axis under the table.
//!
//! What a reader checks here is that the right stimulus is on the right
//! input, so each source is drawn as the open test drives it, over the part
//! of the test's transient every one of them reads as a line over. Voltages
//! and currents are not drawn against one value axis: each quantity takes
//! its own strip, and the strips share the time axis, which only the lowest
//! one labels.

use egui::{Color32, Ui, vec2};

use crate::simulation::placed_sources::PlacedSource;
use crate::simulation::stimulus_realize::{
    PreviewTiming, PreviewWindow, WaveformTrace, legible_window, sample_trace,
};
use crate::ui::plot::{self, Axis, PlotSpec, Trace, XScale};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::TABLE_EDGE_INSET;
use crate::workbench::app_state::Model;

/// Columns a waveform is sampled over.
const COLUMNS: usize = 480;
/// The least height of a strip, its time labels included. When the table
/// leaves more room below it, the strips share that room.
const STRIP_HEIGHT: f32 = 168.0;
/// The row the legend stands in, above the strips.
const LEGEND_HEIGHT: f32 = 24.0;
/// Air between the status line and the legend.
const TOP_GAP: f32 = 4.0;
/// The least gutter each strip keeps for its value labels, so two strips'
/// plotted areas start at one left edge.
const GUTTER: f32 = 64.0;
/// The swatch beside each name in the legend.
const SWATCH: f32 = 14.0;
/// Air between a swatch and its name.
const SWATCH_GAP: f32 = 4.0;

/// One drawn source: its name, its quantity and its samples.
struct Line {
    /// The reference, under the occurrence when it is not the testbench's,
    /// and what drives it.
    name: String,
    voltage: bool,
    /// Its place in the theme's cycle of trace colours.
    slot: usize,
    times: Vec<f64>,
    /// The values, or each column's highest where the window is an
    /// envelope.
    values: Vec<f64>,
    /// Each column's lowest, where the window is an envelope.
    lows: Option<Vec<f64>>,
}

/// The waveforms of the selected sources, or why one cannot be drawn.
pub(super) struct Overlay {
    lines: Vec<Line>,
    /// A sentence for each selected source the engine cannot draw.
    refusals: Vec<String>,
    window: PreviewWindow,
    timing: PreviewTiming,
}

impl Overlay {
    /// The waveforms of the source rows among `rows`, as the open test
    /// drives them.
    pub(super) fn of(model: &Model, sources: &[PlacedSource], rows: &[usize]) -> Self {
        let timing = model.stimulus_preview_timing();
        let mut ordered = rows
            .iter()
            .filter(|row| **row < sources.len())
            .copied()
            .collect::<Vec<_>>();
        ordered.sort_unstable();
        let mut refusals = Vec::new();
        let specs = ordered
            .iter()
            .filter_map(|row| {
                let source = &sources[*row];
                match model.test_source_spec(source)? {
                    Ok(spec) => Some((source, spec)),
                    Err(refusal) => {
                        refusals.push(format!("{} is not drawn: {refusal}", source.reference));
                        None
                    }
                }
            })
            .collect::<Vec<_>>();
        let window = legible_window(
            &specs.iter().map(|(_, spec)| spec).collect::<Vec<_>>(),
            timing,
            COLUMNS,
        );
        let lines = specs
            .iter()
            .enumerate()
            .map(|(index, (source, spec))| {
                let (times, values, lows) = match sample_trace(spec, window, timing) {
                    WaveformTrace::Curve(samples) => {
                        let (times, values) = samples.into_iter().unzip();
                        (times, values, None)
                    }
                    WaveformTrace::Envelope { columns, .. } => (
                        columns.iter().map(|column| column.time).collect(),
                        columns.iter().map(|column| column.maximum).collect(),
                        Some(columns.iter().map(|column| column.minimum).collect()),
                    ),
                };
                Line {
                    name: line_name(source),
                    voltage: source.is_voltage,
                    slot: index,
                    times,
                    values,
                    lows,
                }
            })
            .collect();
        Self {
            lines,
            refusals,
            window,
            timing,
        }
    }

    /// Whether there is anything to draw or say.
    fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.refusals.is_empty()
    }

    /// The quantities drawn, voltage first: each takes a strip.
    fn strips(&self) -> Vec<bool> {
        [true, false]
            .into_iter()
            .filter(|voltage| self.lines.iter().any(|line| line.voltage == *voltage))
            .collect()
    }

    /// The least height the overlay takes under the table.
    pub(super) fn height(&self) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        TOP_GAP
            + LEGEND_HEIGHT
            + self.strips().len() as f32 * STRIP_HEIGHT
            + self.refusals.len() as f32 * LEGEND_HEIGHT
    }

    /// Draw the legend, then a strip per quantity on one time axis.
    pub(super) fn show(&self, ui: &mut Ui, model: &Model) {
        if self.is_empty() {
            return;
        }
        let t = Tokens::get(ui.ctx());
        ui.add_space(TOP_GAP);
        self.legend(ui);
        for refusal in &self.refusals {
            ui.horizontal(|ui| {
                ui.add_space(TABLE_EDGE_INSET);
                let _ = super::super::page_kit::note_line(
                    ui,
                    refusal,
                    super::super::page_kit::Tone::Warn,
                );
            });
        }
        let digits = super::super::page_variables::significant_digits(model);
        let strips = self.strips();
        let width = ui.available_width();
        // What the table left below it is the plot's: a tall window draws
        // taller strips rather than an empty page under short ones.
        let spare = ui.available_height();
        let strip_height = if spare.is_finite() {
            (spare / strips.len().max(1) as f32).max(STRIP_HEIGHT)
        } else {
            STRIP_HEIGHT
        };
        for (index, voltage) in strips.iter().enumerate() {
            let last = index + 1 == strips.len();
            let lines = self
                .lines
                .iter()
                .filter(|line| line.voltage == *voltage)
                .collect::<Vec<_>>();
            let unit = if *voltage { "V" } else { "A" };
            let (low, high) = value_range(&lines);
            let name = format!(
                "{} of {}",
                if *voltage { "Voltages" } else { "Currents" },
                lines
                    .iter()
                    .map(|line| line.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let detail = self.timing.caption();
            let mut spec = PlotSpec::new(
                Axis::linear(self.window.start, self.window.stop, "s"),
                XScale::Linear,
                Axis::linear(low, high, unit),
            )
            .accessible_name(&name)
            .accessible_detail(&detail)
            .with_significant_digits(digits);
            spec.left_margin = GUTTER;
            // The plot ends where the table's words do, so its last time
            // stands inside the page rather than on the window's edge.
            spec.right_margin = Some(TABLE_EDGE_INSET);
            if !last {
                spec = spec.without_x_axis_chrome();
            }
            for line in &lines {
                let color = trace_color(&t, line.slot);
                spec.traces
                    .push(Trace::new(&line.times, &line.values, color));
                if let Some(lows) = &line.lows {
                    spec.traces.push(Trace::new(&line.times, lows, color));
                }
            }
            let readout = |time: f64| {
                lines
                    .iter()
                    .filter_map(|line| {
                        let value = value_at(line, time)?;
                        Some((
                            line.name.clone(),
                            rspice_results::number_format::fmt_si_signed(value, unit, digits),
                        ))
                    })
                    .collect::<Vec<plot::ReadoutRow>>()
            };
            ui.push_id(("stimuli overlay", index), |ui| {
                ui.allocate_ui_with_layout(
                    vec2(width, strip_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_size(vec2(width, strip_height));
                        let _ = plot::show(
                            ui,
                            &spec,
                            &mut plot::DecimationCache::default(),
                            None,
                            Some(&readout),
                        );
                    },
                );
            });
        }
    }

    /// One swatch and name per drawn source, on one row.
    fn legend(&self, ui: &mut Ui) {
        let t = Tokens::get(ui.ctx());
        let font = theme::sans(tokens::FS_0, FontWeight::Regular);
        ui.horizontal(|ui| {
            ui.set_min_height(LEGEND_HEIGHT);
            ui.add_space(TABLE_EDGE_INSET);
            for line in &self.lines {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(SWATCH, LEGEND_HEIGHT), egui::Sense::hover());
                ui.painter().line_segment(
                    [rect.left_center(), rect.right_center()],
                    egui::Stroke::new(2.0, trace_color(&t, line.slot)),
                );
                ui.add_space(SWATCH_GAP);
                ui.label(
                    egui::RichText::new(&line.name)
                        .font(font.clone())
                        .color(t.color.text_dim),
                );
                ui.add_space(12.0);
            }
            if let Some(caption) = (!self.lines.is_empty()).then(|| self.timing.caption()) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(TABLE_EDGE_INSET);
                    ui.label(
                        egui::RichText::new(caption)
                            .font(font.clone())
                            .color(t.color.text_faint),
                    );
                });
            }
        });
    }
}

/// The theme's trace colour for slot `slot` of its cycle.
fn trace_color(t: &Tokens, slot: usize) -> Color32 {
    t.color.traces[slot % t.color.traces.len()]
}

/// What the legend and the readout call a source: its reference, under its
/// occurrence when that is not the testbench, and what drives it.
fn line_name(source: &PlacedSource) -> String {
    let reference = match source.occurrence.as_ref().filter(|path| !path.is_root()) {
        Some(occurrence) => format!("{occurrence}/{}", source.reference),
        None => source.reference.clone(),
    };
    match source.test.chosen() {
        Some(chosen) => format!("{reference} \u{b7} {}", chosen.name),
        None => reference,
    }
}

/// The value range `lines` span, widened so a flat line sits inside the
/// strip rather than on its edge.
fn value_range(lines: &[&Line]) -> (f64, f64) {
    let (low, high) = lines
        .iter()
        .flat_map(|line| line.values.iter().chain(line.lows.iter().flatten()))
        .copied()
        .filter(|value| value.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    if !low.is_finite() || !high.is_finite() {
        return (-1.0, 1.0);
    }
    let span = high - low;
    let pad = if span > 0.0 {
        span * 0.08
    } else if low != 0.0 {
        low.abs() * 0.1
    } else {
        1.0
    };
    (low - pad, high + pad)
}

/// `line`'s value nearest `time`.
fn value_at(line: &Line, time: f64) -> Option<f64> {
    let at = line
        .times
        .iter()
        .enumerate()
        .min_by(|(_, left), (_, right)| (**left - time).abs().total_cmp(&(**right - time).abs()))?
        .0;
    line.values.get(at).copied()
}
