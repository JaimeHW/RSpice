//! The engine's own evaluation of the stimulus, drawn on the kit plot.
//!
//! This is the band the instrument is for. Every other band describes the
//! definition; this one shows what a run will do with it, sampled by the same
//! evaluator the transient steps with. It is drawn on the plot every Results
//! pane draws on, so it reads with the same axis grammar and answers the same
//! gestures: the wheel zooms time about the pointer, a drag pans, a Shift-drag
//! draws a zoom box, a double-click goes back to the shape's own window, and
//! two clicks place the A and B cursors, whose readings and difference the
//! strip states.
//!
//! A window holding more cycles than it has columns is drawn as a band between
//! each column's measured extremes rather than as a polyline through samples
//! that would land wherever the grid's own phase put them; the strip says
//! which it is. A noise or random shape is one realisation of the train a run
//! draws, and says so. A level with no shape over time is stated, not drawn as
//! a flat line.

use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use rspice_ui_kit::plot::{
    self, Axis, CursorPair, DecimationCache, InteractionMode, PlotMapper, PlotSpec, ReadoutRow,
    Trace, XScale,
};

use crate::simulation::stimulus_realize::{
    Guide, PreviewWindow, Readout, StimulusRealization, TraceReading, WaveformTrace,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{ViewOption, view_switch};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::localization::MessageCatalog;
use crate::workbench::state::{NAME_FIELD, POINTS_FIELD, PreviewSpan, read_field};
use rspice_design::properties::pwl_table;
use rspice_results::number_format::fmt_reading;
use rspice_vocabulary::quantity::{EngineeringPrecision, format_engineering_value_with};

use super::{Stage, StageAction};

/// The decimals written past a grid step's own decade: a grid line is a
/// quarter of a 1, 2 or 5, which takes two more, and a time counted from a
/// delay off the grid a few again.
const GRID_DIGITS: f64 = 5.0;
/// Height of one row of the strip above the plot.
const STRIP_ROW: f32 = 26.0;
/// The strip's two rows: the window and what the curve is, then the figures.
const STRIP_HEIGHT: f32 = 2.0 * STRIP_ROW;
/// How close a pointer has to be to a PWL marker to take it.
const MARKER_GRAB: f32 = 7.0;
/// The pen of a primary trace, as every Results pane draws it.
const TRACE_WIDTH: f32 = 1.8;
/// The pen of an envelope's edges.
const ENVELOPE_WIDTH: f32 = 1.4;
/// Air between a readout's label and its value, and between two readouts.
const READOUT_GAP: f32 = 4.0;
const READOUT_SPACING: f32 = 12.0;
/// The width of one typed window field.
const WINDOW_FIELD_WIDTH: f32 = 84.0;
/// Air two guide labels keep between them before they are read as one.
const GUIDE_LABEL_GAP: f32 = 6.0;

pub(super) fn show(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let band = ui.available_rect_before_wrap();
    // The strip holds ways of looking at a curve and the curve's figures: a
    // plot that draws none gives its rows to the statement instead.
    let has_strip = draws_a_curve(&stage.realization) || being_drawn(&stage.realization);
    let strip_height = if has_strip { STRIP_HEIGHT } else { 0.0 };
    let strip = Rect::from_min_max(
        band.min,
        Pos2::new(band.right(), band.top() + strip_height.min(band.height())),
    );
    let plot = Rect::from_min_max(Pos2::new(band.left(), strip.bottom()), band.max);
    // The curve stands on the document well every Results pane fills, its
    // figures on the well's first row as a pane's legend is. The window row
    // stays on the page, as the toolbar band over a pane does.
    let figures_top = (strip.bottom() - STRIP_ROW).max(band.top());
    let well = Rect::from_min_max(Pos2::new(band.left(), figures_top), band.max);
    ui.painter()
        .rect_filled(well, 0.0, Tokens::get(ui.ctx()).color.canvas_bg);
    let digits = significant_digits(cx);
    plot_body(ui, cx, stage, plot, digits, actions);
    if has_strip {
        strip_rows(ui, cx.wb.messages(), stage, strip, digits, actions);
    }
}

/// The reader's significant-digits preference, which every figure here is
/// spelled in, as every Results readout is.
fn significant_digits(cx: &Cx<'_, DesignFeature>) -> usize {
    usize::from(
        cx.model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get(),
    )
}

/// The two strip rows: the window, what the curve is and the cursors' clear
/// verb; then the figures and the cursors' readings.
fn strip_rows(
    ui: &mut Ui,
    messages: MessageCatalog,
    stage: &Stage,
    rect: Rect,
    digits: usize,
    actions: &mut Vec<StageAction>,
) {
    let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), STRIP_ROW));
    let bottom = Rect::from_min_max(Pos2::new(rect.left(), top.bottom()), rect.max);
    window_row(ui, messages, stage, top, digits, actions);
    figures_row(ui, stage, bottom, digits);
}

/// The named windows, the typed one, and what the curve is.
fn window_row(
    ui: &mut Ui,
    messages: MessageCatalog,
    stage: &Stage,
    rect: Rect,
    digits: usize,
    actions: &mut Vec<StageAction>,
) {
    let tokens = Tokens::get(ui.ctx());
    let realization = &stage.realization;
    let clear_width = if stage.cursors.any() { 116.0 } else { 0.0 };
    let leading = Rect::from_min_max(
        rect.min,
        Pos2::new((rect.right() - clear_width).max(rect.left()), rect.bottom()),
    );
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(leading));
    row.set_clip_rect(ui.clip_rect().intersect(leading));
    row.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.add_space(8.0);
        let words = PreviewSpan::ALL.map(|span| {
            messages.text(
                if span == PreviewSpan::Transient && !stage.timing.stop_is_the_tests() {
                    MessageId::StimulusSpanDefaultTransient
                } else {
                    span.message()
                },
            )
        });
        let options = words.each_ref().map(|label| ViewOption {
            label: label.as_str(),
            unavailable: None,
        });
        // A window the reader chose is neither of the named two.
        let selected = PreviewSpan::ALL
            .iter()
            .position(|span| *span == stage.span)
            .unwrap_or(PreviewSpan::ALL.len());
        if let Some(index) = view_switch(ui, "workbench.stimulus.proof.span", &options, selected) {
            actions.push(StageAction::SetSpan(PreviewSpan::ALL[index]));
        }
        ui.add_space(10.0);
        window_fields(ui, realization.window, digits, actions);
        ui.add_space(10.0);
        let mut notes = Vec::new();
        if let Some(caption) = realization.trace.caption() {
            notes.push(caption);
        }
        if let Some(realisation) = &realization.realisation {
            let seed = realisation.seed.map_or_else(
                || messages.text(MessageId::StimulusSeedDefault),
                |seed| messages.format(MessageId::StimulusSeed, &[("seed", &seed.to_string())]),
            );
            let draw = match realisation.band {
                Some(_) => MessageId::StimulusDrawBand,
                None => MessageId::StimulusDraw,
            };
            notes.push(messages.format(draw, &[("seed", &seed)]));
            notes.push(messages.text(MessageId::StimulusDrawDepends));
        }
        notes.extend(values_used(realization, digits));
        for note in notes {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(note)
                        .font(theme::mono(tokens::FS_MICRO, FontWeight::Regular))
                        .color(tokens.color.text_dim),
                )
                .truncate(),
            );
            ui.add_space(10.0);
        }
    });
    if clear_width > 0.0 {
        let trailing = Rect::from_min_max(Pos2::new(leading.right(), rect.top()), rect.max);
        let mut right = ui.new_child(egui::UiBuilder::new().max_rect(trailing));
        right.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(8.0);
            if rspice_ui_kit::widgets::Button::new(&messages.text(MessageId::StimulusClearCursors))
                .compact()
                .show(ui)
                .clicked()
            {
                actions.push(StageAction::ClearCursors);
            }
        });
    }
}

/// The test's values the stimulus was drawn with, `VDD = 3.3, VBIAS = 1.2`,
/// or nothing when it reads none.
fn values_used(realization: &StimulusRealization, digits: usize) -> Option<String> {
    (!realization.variables.is_empty()).then(|| {
        realization
            .variables
            .iter()
            .map(|variable| {
                format!(
                    "{} = {}",
                    variable.name,
                    fmt_reading(variable.value, "", digits)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// The typed window: where it starts and where it stops, in seconds, as the
/// plot shows it. A window typed and left, or confirmed with Enter, is the
/// window drawn; a field left as it was changes nothing.
fn window_fields(
    ui: &mut Ui,
    window: PreviewWindow,
    digits: usize,
    actions: &mut Vec<StageAction>,
) {
    let id = ui.make_persistent_id("workbench.stimulus.proof.window");
    let shown = [window.start, window.stop].map(|end| field_text(end, digits));
    let mut texts: [String; 2] = ui
        .data(|data| data.get_temp(id))
        .unwrap_or_else(|| shown.clone());
    let mut typed = None;
    for (index, label) in ["From", "To"].into_iter().enumerate() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(label)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(Tokens::get(ui.ctx()).color.text_dim),
            )
            .selectable(false),
        );
        ui.add_space(4.0);
        let response = rspice_ui_kit::widgets::compact_mono_input_with_unit(
            ui,
            &format!("Window {}", label.to_lowercase()),
            &mut texts[index],
            WINDOW_FIELD_WIDTH,
            "s",
        );
        if response.lost_focus() {
            typed = Some(index);
        } else if !response.has_focus() {
            texts[index].clone_from(&shown[index]);
        }
        ui.add_space(8.0);
    }
    if typed.is_some() {
        match typed_window(&texts, &shown, window) {
            Some((start, stop)) => {
                actions.push(StageAction::SetSpan(PreviewSpan::Window { start, stop }));
            }
            None => texts = shown,
        }
    }
    ui.data_mut(|data| data.insert_temp(id, texts));
}

/// The window the From and To fields ask for, or `None` when they ask for no
/// change or for no window.
///
/// The fields show the window rounded to the reader's digits, so an end is
/// compared by the value its text reads, not with the window's exact end: a
/// field focused and left as it was changes nothing, and an end left as it
/// was keeps its exact value while the other one moves.
fn typed_window(
    texts: &[String; 2],
    shown: &[String; 2],
    window: PreviewWindow,
) -> Option<(f64, f64)> {
    let read = |text: &str| {
        crate::quantity::parse_typed_value(text)
            .ok()
            .filter(|value| value.is_finite())
    };
    let exact = [window.start, window.stop];
    let mut changed = false;
    let mut ends = [0.0; 2];
    for index in 0..2 {
        let value = read(&texts[index])?;
        if read(&shown[index]) == Some(value) {
            ends[index] = exact[index];
        } else {
            changed = true;
            ends[index] = value;
        }
    }
    let [start, stop] = ends;
    (changed && stop > start).then_some((start, stop))
}

/// A window end as the field shows it: in the reader's significant digits,
/// so a stop of `0.10499999` reads `105m`, and in text the field reads back.
fn field_text(value: f64, digits: usize) -> String {
    let rounded = if value == 0.0 || !value.is_finite() {
        value
    } else {
        let places = i32::try_from(digits).unwrap_or(i32::MAX).max(1)
            - 1
            - value.abs().log10().floor() as i32;
        let scale = 10f64.powi(places);
        (value * scale).round() / scale
    };
    crate::quantity::engineering::format_engineering_value_with(
        rounded,
        crate::quantity::EngineeringPrecision::Adaptive,
    )
}

/// The figures the engine resolved, as many as the row holds, and every one
/// of them in a hover on the rest; then the cursors' readings.
fn figures_row(ui: &mut Ui, stage: &Stage, rect: Rect, digits: usize) {
    let tokens = Tokens::get(ui.ctx());
    let realization = &stage.realization;
    let cursor_text = cursor_readout(realization, stage.cursors, unit(stage), digits);
    let label_font = theme::sans(tokens::FS_MICRO, FontWeight::Regular);
    let value_font = theme::mono(tokens::FS_0, FontWeight::Medium);
    let cursor_width = cursor_text.as_ref().map_or(0.0, |text| {
        ui.painter()
            .layout_no_wrap(text.clone(), value_font.clone(), tokens.color.text)
            .size()
            .x
            + 16.0
    });
    let leading = Rect::from_min_max(
        rect.min,
        Pos2::new(
            (rect.right() - cursor_width).max(rect.left()),
            rect.bottom(),
        ),
    );
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(leading));
    row.set_clip_rect(ui.clip_rect().intersect(leading));
    row.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.add_space(8.0);
        let texts = realization
            .derived
            .iter()
            .map(|readout| (readout.label.clone(), readout.reading.text(digits)))
            .collect::<Vec<_>>();
        let more_width = 64.0;
        for (shown, (label, value)) in texts.iter().enumerate() {
            let label_galley = ui.painter().layout_no_wrap(
                label.clone(),
                label_font.clone(),
                tokens.color.text_faint,
            );
            let value_galley =
                ui.painter()
                    .layout_no_wrap(value.clone(), value_font.clone(), tokens.color.text);
            let size = Vec2::new(
                label_galley.size().x + READOUT_GAP + value_galley.size().x,
                label_galley.size().y.max(value_galley.size().y),
            );
            let room = leading.right()
                - 4.0
                - if shown + 1 < texts.len() {
                    more_width
                } else {
                    0.0
                };
            if ui.next_widget_position().x + size.x > room {
                more(ui, &texts[shown..], &texts);
                break;
            }
            let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
            ui.painter().galley(
                Pos2::new(rect.left(), rect.bottom() - label_galley.size().y - 0.5),
                label_galley,
                tokens.color.text_faint,
            );
            ui.painter().galley(
                Pos2::new(
                    rect.right() - value_galley.size().x,
                    rect.bottom() - value_galley.size().y,
                ),
                value_galley,
                tokens.color.text,
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Label,
                    ui.is_enabled(),
                    format!("{label} {value}"),
                )
            });
            ui.add_space(READOUT_SPACING);
        }
    });
    if let Some(text) = cursor_text {
        let at = Pos2::new(rect.right() - 8.0, rect.center().y);
        ui.painter().text(
            at,
            Align2::RIGHT_CENTER,
            &text,
            value_font,
            tokens.color.text_dim,
        );
        let response = ui.interact(
            Rect::from_min_max(Pos2::new(leading.right(), rect.top()), rect.max),
            ui.id().with("workbench.stimulus.proof.cursors"),
            Sense::hover(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text.as_str())
        });
    }
}

/// The figures a row had no room for, behind one word whose hover lists them
/// all, so a figure is never dropped without a mark.
fn more(ui: &mut Ui, hidden: &[(String, String)], all: &[(String, String)]) {
    let tokens = Tokens::get(ui.ctx());
    let text = format!("+{} more", hidden.len());
    let response = ui.add(
        egui::Label::new(
            egui::RichText::new(&text)
                .font(theme::sans(tokens::FS_MICRO, FontWeight::Medium))
                .color(tokens.color.text_dim),
        )
        .sense(Sense::hover()),
    );
    let listed = all
        .iter()
        .map(|(label, value)| format!("{label}  {value}"))
        .collect::<Vec<_>>()
        .join("\n");
    response.on_hover_text(listed);
}

/// The cursors' readings, `A 1 ms 3.3 V · B 2 ms 0 V · Δ 1 ms −3.3 V`, or
/// nothing while neither is placed. A cursor outside what the plot draws
/// reads a dash, and so does the difference.
fn cursor_readout(
    realization: &StimulusRealization,
    cursors: CursorPair,
    unit: &str,
    digits: usize,
) -> Option<String> {
    let reading = |time: f64| -> Option<(String, Option<f64>)> {
        match realization.trace.reading_at(time)? {
            TraceReading::Sample { value, .. } => {
                Some((fmt_reading(value, unit, digits), Some(value)))
            }
            TraceReading::Band {
                minimum, maximum, ..
            } => Some((
                format!(
                    "{} to {}",
                    fmt_reading(minimum, unit, digits),
                    fmt_reading(maximum, unit, digits)
                ),
                None,
            )),
        }
    };
    let mut parts = Vec::new();
    let mut values = [None, None];
    let mut outside = false;
    for (slot, (letter, at)) in [("A", cursors.a), ("B", cursors.b)].into_iter().enumerate() {
        let Some(time) = at else { continue };
        let text = match reading(time) {
            Some((text, value)) => {
                values[slot] = value;
                text
            }
            None => {
                outside = true;
                "\u{2014}".to_owned()
            }
        };
        parts.push(format!(
            "{letter} {} {text}",
            fmt_reading(time, "s", digits)
        ));
    }
    if outside && cursors.a.is_some() && cursors.b.is_some() {
        parts.push("\u{394} \u{2014}".to_owned());
    } else if let (Some(a), Some(b)) = (cursors.a, cursors.b) {
        let difference = match values {
            [Some(first), Some(second)] => {
                format!(" {}", fmt_reading(second - first, unit, digits))
            }
            _ => String::new(),
        };
        parts.push(format!(
            "\u{394} {}{difference}",
            fmt_reading(b - a, "s", digits)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

/// Whether the plot draws a curve, rather than a statement where one would
/// have been: a level, or a stimulus the engine refused, draws none.
fn draws_a_curve(realization: &StimulusRealization) -> bool {
    realization.readouts.is_some() && realization.defect.is_none() && !realization.level_only
}

/// Whether the curve is a noise train still being drawn, which is a curve
/// to come rather than none.
fn being_drawn(realization: &StimulusRealization) -> bool {
    realization
        .defect
        .as_deref()
        .is_some_and(crate::simulation::stimulus_realize::is_being_drawn)
}

/// Why there is no curve, as the plot says it: the sentence under the first
/// refused field of the stimulus when one is, and the engine's refusal only
/// when none is.
///
/// A refused field is the cause; what the engine then says about the card
/// is its knock-on (a register length of 7.5 leaves the card with no taps,
/// and the engine asks for taps), and a second sentence naming the same
/// cause in other words sends the reader to look for a second fault. The
/// name shapes no waveform, so a refused name is not the reason for one.
fn shown_defect(stage: &Stage) -> Option<&str> {
    let defect = stage.realization.defect.as_deref()?;
    if crate::simulation::stimulus_realize::is_being_drawn(defect) {
        return Some(defect);
    }
    Some(
        stage
            .findings
            .iter()
            .find(|finding| {
                finding.blocking()
                    && finding
                        .field
                        .as_deref()
                        .is_some_and(|field| field != NAME_FIELD)
            })
            .map_or(defect, |finding| finding.message.as_str()),
    )
}

/// The plot, or the statement standing where a curve would have been.
fn plot_body(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    rect: Rect,
    digits: usize,
    actions: &mut Vec<StageAction>,
) {
    let realization = &stage.realization;
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let label = accessible_label(cx, stage, digits);
    let Some(readouts) = realization.readouts.filter(|_| draws_a_curve(realization)) else {
        if let Some(defect) = realization.defect.as_deref() {
            crate::properties::source_preview::redraw_while_being_drawn(ui.ctx(), defect);
        }
        statement(ui, cx, stage, rect, &label, digits);
        return;
    };
    let colors = Tokens::get(ui.ctx()).color;
    // The waveform is drawn in the colour every results pane gives its first
    // trace, here and in every list and dialog that draws a stimulus.
    let ink = colors.traces[0];
    let window = realization.window;
    let band = realization
        .realisation
        .as_ref()
        .and_then(|realisation| realisation.band);
    let (low, high) = band.map_or((readouts.minimum, readouts.maximum), |(below, above)| {
        (readouts.minimum.min(below), readouts.maximum.max(above))
    });
    let (low, high) = value_range(low, high);
    let mut x_axis = Axis::linear(window.start, window.stop, "s");
    if window.start > 0.0 && realization.delay > 0.0 {
        // A window that starts past zero says where the shape's delay is.
        x_axis = x_axis.with_label(format!(
            "TIME (TD {})",
            fmt_reading(realization.delay, "s", digits)
        ));
    }
    let unit = unit(stage);
    let y_axis = Axis::linear(low, high, unit);
    let x_step = grid_step(&x_axis);
    let y_step = grid_step(&y_axis);
    let (times, values): (Vec<f64>, Vec<f64>) = match &realization.trace {
        WaveformTrace::Curve(samples) => samples.iter().copied().unzip(),
        WaveformTrace::Envelope { .. } => (Vec::new(), Vec::new()),
    };
    let mut spec = PlotSpec::new(x_axis, XScale::Linear, y_axis).accessible_name(&label);
    spec.significant_digits = digits;
    spec.minor_grid = true;
    if !times.is_empty() {
        spec.traces
            .push(Trace::new(&times, &values, ink).width(TRACE_WIDTH));
    }
    let guides = &realization.guides;
    let run_end = realization.run_end;
    let trace = &realization.trace;
    let faint = colors.text_faint;
    spec.underlay = Some(Box::new(move |painter, mapper| {
        if let Some((below, above)) = band {
            let area =
                Rect::from_x_y_ranges(mapper.rect.x_range(), mapper.y(above)..=mapper.y(below));
            painter.rect_filled(area, 0.0, ink.gamma_multiply(0.10));
            // The band's edges, so it reads as a band where the curve fills it.
            for edge in [above, below] {
                painter.hline(
                    mapper.rect.x_range(),
                    mapper.y(edge),
                    Stroke::new(1.0, ink.gamma_multiply(0.45)),
                );
            }
        }
        paint_guides(painter, mapper, guides, faint);
        if let Some(end) = run_end {
            let end_of_run = cx.wb.messages().text(MessageId::StimulusEndOfRun);
            paint_rule(painter, mapper, end, &end_of_run, faint);
        }
        if let WaveformTrace::Envelope { columns, .. } = trace {
            let projected = columns
                .iter()
                .map(|column| {
                    let x = mapper.x(column.time);
                    (
                        Pos2::new(x, mapper.y(column.maximum)),
                        Pos2::new(x, mapper.y(column.minimum)),
                    )
                })
                .collect::<Vec<_>>();
            plot::paint_min_max_band(painter, &projected, ink, ENVELOPE_WIDTH);
        }
    }));
    let letter = stage.working.kind().letter().to_lowercase();
    let hover = |time: f64| -> Vec<ReadoutRow> {
        match trace.reading_at(time) {
            Some(TraceReading::Sample { time, value }) => vec![
                ("t".to_owned(), fmt_reading(time, "s", digits)),
                (letter.clone(), fmt_reading(value, unit, digits)),
            ],
            Some(TraceReading::Band {
                time,
                minimum,
                maximum,
            }) => vec![
                ("t".to_owned(), fmt_reading(time, "s", digits)),
                (
                    letter.clone(),
                    format!(
                        "{} to {}",
                        fmt_reading(minimum, unit, digits),
                        fmt_reading(maximum, unit, digits)
                    ),
                ),
            ],
            None => Vec::new(),
        }
    };
    plot::set_interaction_mode(ui.ctx(), InteractionMode::All);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    let response = plot::show(
        &mut child,
        &spec,
        &mut DecimationCache::default(),
        Some(&stage.cursors),
        Some(&hover),
    );
    let mapper = Projection::of(&response);
    let dragged = markers(
        ui,
        stage,
        &mapper,
        &response.response,
        (x_step, y_step),
        actions,
    );
    if dragged {
        return;
    }
    if response.view.reset {
        actions.push(StageAction::SetSpan(PreviewSpan::Fit));
    } else if let Some((start, stop)) = response.view.x
        && start.is_finite()
        && stop.is_finite()
        && stop > start
    {
        actions.push(StageAction::SetSpan(PreviewSpan::Window { start, stop }));
    }
    if let Some((cursor, time)) = response.cursor_drag {
        actions.push(StageAction::MoveCursor(cursor, time));
    } else if let Some(time) = response.clicked_x {
        actions.push(StageAction::PlaceCursor(time));
    }
}

/// A value range with room above and below the curve, and a range of its own
/// for a curve that holds one level.
fn value_range(low: f64, high: f64) -> (f64, f64) {
    if high - low > f64::EPSILON * high.abs().max(low.abs()).max(f64::MIN_POSITIVE) {
        return plot::padded_fit((low, high));
    }
    let pad = if high == 0.0 { 1.0 } else { high.abs() * 0.1 };
    (low - pad, high + pad)
}

/// The step between two lines of an axis' visible grid: a quarter of its
/// tick step, which is where the plot draws its minor lines.
fn grid_step(axis: &Axis) -> f64 {
    let step = axis
        .ticks
        .windows(2)
        .map(|pair| pair[1].0 - pair[0].0)
        .find(|step| *step > 0.0)
        .unwrap_or((axis.max - axis.min).abs());
    step / 4.0
}

/// The plot's data-to-screen mapping as it drew this frame, for what is drawn
/// over it and for a pointer read against it.
struct Projection {
    rect: Rect,
    x: (f64, f64),
    y: (f64, f64),
}

impl Projection {
    fn of(response: &plot::PlotResponse) -> Self {
        Self {
            rect: response.plot_rect,
            x: response.axes.0,
            y: response.axes.1,
        }
    }

    fn screen(&self, time: f64, value: f64) -> Pos2 {
        let across = ((time - self.x.0) / (self.x.1 - self.x.0)) as f32;
        let up = ((value - self.y.0) / (self.y.1 - self.y.0)) as f32;
        Pos2::new(
            self.rect.left() + across * self.rect.width(),
            self.rect.bottom() - up * self.rect.height(),
        )
    }

    fn data(&self, at: Pos2) -> (f64, f64) {
        let across = f64::from((at.x - self.rect.left()) / self.rect.width());
        let up = f64::from((self.rect.bottom() - at.y) / self.rect.height());
        (
            self.x.0 + across * (self.x.1 - self.x.0),
            self.y.0 + up * (self.y.1 - self.y.0),
        )
    }
}

/// What a PWL drag is moving, held between frames.
#[derive(Debug, Clone, Copy)]
struct Drag {
    index: usize,
    /// Where the point stood when it was taken, and where the pointer did.
    from: (f64, f64),
    pressed: (f64, f64),
    /// Which of its two coordinates a drag may move: those the table writes
    /// as numbers.
    moves: (bool, bool),
    at: (f64, f64),
    /// The times the point may move between, and the time it must stay
    /// after, as its marker states them.
    reach: (f64, f64),
    after: Option<f64>,
}

impl Drag {
    /// Carry the point to where a pointer at `to` takes it, on a grid `snap`
    /// apart. A coordinate moves once the pointer has gone a whole grid step
    /// along it, so a point pulled straight up keeps its time as written.
    fn carry(&mut self, to: (f64, f64), snap: (f64, f64)) {
        let moved = |moves: bool, to: f64, pressed: f64, step: f64| {
            (moves && (to - pressed).abs() >= step).then_some(to - pressed)
        };
        self.at = (
            moved(self.moves.0, to.0, self.pressed.0, snap.0)
                .map_or(self.from.0, |by| self.time(self.from.0 + by, snap.0)),
            moved(self.moves.1, to.1, self.pressed.1, snap.1)
                .map_or(self.from.1, |by| snapped(self.from.1 + by, snap.1)),
        );
    }

    /// The time a drag to `time` puts the point at: on the grid `step` apart,
    /// held between its neighbours' times (an equal time is a step), and past
    /// the repeat time when the table repeats from before it, on the first
    /// grid line after it.
    fn time(&self, time: f64, step: f64) -> f64 {
        let (earliest, latest) = self.reach;
        let held = snapped(time, step).min(latest).max(earliest);
        match self.after {
            Some(after) if held <= after => {
                let past = if step.is_finite() && step > 0.0 {
                    ((after / step).floor() + 1.0) * step
                } else {
                    self.at.0
                };
                past.max(earliest)
            }
            _ => held,
        }
    }
}

/// The authored PWL points: a click selects one, and a drag moves it, snapped
/// to the plot's visible grid, as one change when it is let go. Reports
/// whether a point is being dragged, so the drag does not also pan the plot.
fn markers(
    ui: &Ui,
    stage: &Stage,
    mapper: &Projection,
    response: &egui::Response,
    snap: (f64, f64),
    actions: &mut Vec<StageAction>,
) -> bool {
    let realization = &stage.realization;
    if realization.markers.is_empty() {
        return false;
    }
    let colors = Tokens::get(ui.ctx()).color;
    let ink = colors.traces[0];
    let id = ui.make_persistent_id("workbench.stimulus.proof.drag");
    let mut drag: Option<Drag> = ui.data(|data| data.get_temp(id));
    let pointer = response.interact_pointer_pos().or(response.hover_pos());
    let near = |at: Pos2| {
        realization
            .markers
            .iter()
            .find(|marker| mapper.screen(marker.time, marker.value).distance(at) <= MARKER_GRAB)
    };
    // A drag starts only once the pointer has left the press by more than a
    // click's slack, so the point taken is the one under the press.
    let pressed_at = ui.input(|input| input.pointer.press_origin());
    if response.drag_started()
        && !stage.read_only
        && let Some(pressed) = pressed_at.or(pointer)
        && let Some(marker) = near(pressed)
        && (marker.time_moves || marker.level_moves)
    {
        let from = (marker.time, marker.value);
        drag = Some(Drag {
            index: marker.index,
            from,
            pressed: mapper.data(pressed),
            moves: (marker.time_moves, marker.level_moves),
            at: from,
            reach: marker.reach,
            after: marker.after,
        });
        actions.push(StageAction::SelectPoint(Some(marker.index)));
    }
    if let Some(held) = drag.as_mut()
        && response.dragged()
        && let Some(at) = pointer
    {
        held.carry(mapper.data(at), snap);
    }
    let released = drag.filter(|_| response.drag_stopped());
    if let Some(done) = released {
        if let Some(points) = moved_point(stage, done, snap) {
            actions.push(StageAction::SetPoints(points));
        }
        drag = None;
    }
    ui.data_mut(|data| match drag {
        Some(held) => {
            data.insert_temp(id, held);
        }
        None => {
            data.remove::<Drag>(id);
        }
    });
    for marker in &realization.markers {
        let (time, value) = match drag.filter(|held| held.index == marker.index) {
            Some(held) => held.at,
            None => (marker.time, marker.value),
        };
        let center = mapper.screen(time, value);
        if !mapper.rect.expand(4.0).contains(center) {
            continue;
        }
        let selected = stage.selected_point == Some(marker.index);
        ui.painter().circle(
            center,
            if selected { 4.5 } else { 3.0 },
            if selected { ink } else { colors.canvas_bg },
            Stroke::new(1.2, ink),
        );
    }
    if drag.is_none()
        && released.is_none()
        && response.clicked()
        && let Some(marker) = pointer.and_then(near)
    {
        actions.push(StageAction::SelectPoint(Some(marker.index)));
        return true;
    }
    drag.is_some() || released.is_some()
}

/// `value` on the nearest line of a grid `step` apart.
fn snapped(value: f64, step: f64) -> f64 {
    if step.is_finite() && step > 0.0 {
        (value / step).round() * step
    } else {
        value
    }
}

/// The authored table with one point moved, every other token as written.
///
/// The table is the card's own text and the point table edits it token by
/// token, so a drag does too: only the coordinate that moved is rewritten,
/// and a time someone wrote as `1m` elsewhere in the table stays `1m`. A
/// point held at a neighbour's time takes that time as the neighbour writes
/// it, so the two stay one step. `None` when nothing moved.
fn moved_point(stage: &Stage, drag: Drag, snap: (f64, f64)) -> Option<String> {
    let mut tokens = pwl_table::tokens(&read_field(&stage.working, POINTS_FIELD));
    let slot = drag.index.checked_mul(2)?;
    if slot + 1 >= tokens.len() || drag.at == drag.from {
        return None;
    }
    let (time, value) = drag.at;
    if time != drag.from.0 {
        let neighbour = if time <= drag.reach.0 {
            slot.checked_sub(2)
        } else if time >= drag.reach.1 {
            Some(slot + 2)
        } else {
            None
        };
        let written = neighbour
            .and_then(|slot| tokens.get(slot))
            .filter(|token| {
                // No point is dragged to before the source's delay.
                !matches!(pwl_table::reading(token), pwl_table::Reading::Number(time) if time < 0.0)
            })
            .cloned();
        tokens[slot] = written
            .unwrap_or_else(|| on_the_grid((time - stage.realization.delay).max(0.0), snap.0));
    }
    if value != drag.from.1 {
        tokens[slot + 1] = on_the_grid(value, snap.1);
    }
    Some(tokens.join(" "))
}

/// `value` in engineering notation, with the digits a grid `step` apart
/// needs: two lines of the grid never read alike.
fn on_the_grid(value: f64, step: f64) -> String {
    let decade = |number: f64| number.abs().log10().floor();
    let mantissa = if value == 0.0 || !value.is_finite() {
        0.0
    } else {
        (decade(value) / 3.0).floor() * 3.0
    };
    let finest = if step.is_finite() && step > 0.0 {
        mantissa - decade(step) + GRID_DIGITS
    } else {
        3.0
    };
    format_engineering_value_with(
        value,
        EngineeringPrecision::UpTo(finest.clamp(3.0, 12.0) as u8),
    )
}

/// A labelled construction line at one time, in the neutral ink.
fn paint_rule(painter: &egui::Painter, mapper: &PlotMapper, time: f64, label: &str, ink: Color32) {
    let x = mapper.x(time);
    if !(mapper.rect.left()..=mapper.rect.right()).contains(&x) {
        return;
    }
    painter.extend(egui::Shape::dashed_line(
        &[
            Pos2::new(x, mapper.rect.top()),
            Pos2::new(x, mapper.rect.bottom()),
        ],
        Stroke::new(1.0, ink),
        4.0,
        3.0,
    ));
    let font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let galley = painter.layout_no_wrap(label.to_owned(), font, ink);
    let left = if x + 2.0 + galley.size().x <= mapper.rect.right() {
        x + 2.0
    } else {
        x - 2.0 - galley.size().x
    };
    painter.galley(
        Pos2::new(left, mapper.rect.bottom() - galley.size().y - 2.0),
        galley,
        ink,
    );
}

/// The breakpoint rules and their labels, as construction lines in the
/// neutral ink.
///
/// Every rule is drawn where it is. Labels are another matter: a pulse with
/// microsecond edges in a millisecond window puts `TD` and `TR` a pixel apart,
/// and two labels a pixel apart are one smear. Rules whose labels would touch
/// share one label, in time order (`TD·TR`), hung on the first of them.
fn paint_guides(painter: &egui::Painter, mapper: &PlotMapper, guides: &[Guide], ink: Color32) {
    let plot = mapper.rect;
    let font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let width = |text: &str| {
        painter
            .layout_no_wrap(text.to_owned(), font.clone(), ink)
            .size()
            .x
    };
    let mut groups: Vec<(f32, String)> = Vec::new();
    for guide in guides {
        let x = mapper.x(guide.time);
        if !(plot.left()..=plot.right()).contains(&x) {
            continue;
        }
        painter.vline(x, plot.y_range(), Stroke::new(1.0, ink.gamma_multiply(0.6)));
        let touches = groups
            .last()
            .is_some_and(|(start, label)| x < start + 2.0 + width(label) + GUIDE_LABEL_GAP);
        match groups.last_mut().filter(|_| touches) {
            Some((_, label)) => {
                label.push('\u{b7}');
                label.push_str(guide.label);
            }
            None => groups.push((x, guide.label.to_owned())),
        }
    }
    for (x, label) in groups {
        let galley = painter.layout_no_wrap(label, font.clone(), ink);
        let left = if x + 2.0 + galley.size().x <= plot.right() {
            x + 2.0
        } else {
            (x - 2.0 - galley.size().x).max(plot.left())
        };
        painter.galley(Pos2::new(left, plot.top()), galley, ink);
    }
}

/// What a reader who cannot see the plot is told about it.
fn accessible_label(cx: &Cx<'_, DesignFeature>, stage: &Stage, digits: usize) -> String {
    let realization = &stage.realization;
    if let Some(defect) = shown_defect(stage) {
        return defect.to_owned();
    }
    let window = realization.window;
    let waveform = cx.wb.messages().format(
        MessageId::StimulusWaveformOf,
        &[
            ("name", stage.working.name()),
            (
                "span",
                &fmt_reading(window.stop - window.start, "s", digits),
            ),
        ],
    );
    match realization.trace.caption() {
        Some(caption) => format!("{waveform} \u{b7} {caption}"),
        None => waveform,
    }
}

/// Why there is no curve, or the level and small signal a stimulus with no
/// shape over time holds, stated where a curve would have been.
fn statement(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    rect: Rect,
    label: &str,
    digits: usize,
) {
    let tokens = Tokens::get(ui.ctx());
    let realization = &stage.realization;
    let response = ui.interact(
        rect,
        ui.id().with("workbench.stimulus.proof"),
        Sense::hover(),
    );
    let lines: Vec<(String, egui::FontId, Color32)> = match shown_defect(stage) {
        Some(defect) => vec![(
            defect.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            tokens.color.text_dim,
        )],
        // With no strip above it, a level states the values it was drawn
        // with itself.
        None if realization.level_only => {
            level_lines(cx.wb.messages(), &realization.derived, digits)
                .into_iter()
                .chain(values_used(realization, digits))
                .enumerate()
                .map(|(index, line)| {
                    if index == 0 {
                        (
                            line,
                            theme::mono(tokens::FS_1, FontWeight::Medium),
                            tokens.color.text,
                        )
                    } else {
                        (
                            line,
                            theme::mono(tokens::FS_0, FontWeight::Regular),
                            tokens.color.text_dim,
                        )
                    }
                })
                .collect()
        }
        None => vec![(
            cx.wb.messages().text(MessageId::StimulusNoCurve),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            tokens.color.text_dim,
        )],
    };
    let spoken = lines
        .iter()
        .map(|(line, ..)| line.as_str())
        .collect::<Vec<_>>()
        .join(". ");
    let spoken = if realization.level_only {
        spoken
    } else {
        label.to_owned()
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &spoken));
    let galleys = lines
        .into_iter()
        .map(|(line, font, color)| {
            ui.painter()
                .layout(line, font, color, (rect.width() - 32.0).max(80.0))
        })
        .collect::<Vec<_>>();
    let height = galleys
        .iter()
        .map(|galley| galley.size().y + 4.0)
        .sum::<f32>();
    let mut top = rect.center().y - height * 0.5;
    for galley in galleys {
        let left = rect.center().x - galley.size().x * 0.5;
        let size = galley.size();
        ui.painter()
            .galley(Pos2::new(left, top), galley, tokens.color.text);
        top += size.y + 4.0;
    }
}

/// What a level-only stimulus states: its operating point, then its small
/// signal where it has one.
fn level_lines(messages: MessageCatalog, derived: &[Readout], digits: usize) -> Vec<String> {
    let find = |label: &str| derived.iter().find(|readout| readout.label == label);
    let mut lines = Vec::new();
    if let Some(level) = find("OP") {
        lines.push(messages.format(
            MessageId::StimulusDcLevel,
            &[("level", &level.reading.text(digits))],
        ));
    }
    match (find("AC"), find("AC level")) {
        (Some(ac), Some(level)) => lines.push(messages.format(
            MessageId::StimulusAcLevelOf,
            &[
                ("ac", &ac.reading.text(digits)),
                ("level", &level.reading.text(digits)),
            ],
        )),
        (Some(ac), None) => lines
            .push(messages.format(MessageId::StimulusAcOf, &[("ac", &ac.reading.text(digits))])),
        _ => lines.push(messages.text(MessageId::StimulusNoAc)),
    }
    lines.push(messages.text(MessageId::StimulusLevelOnly));
    lines
}

/// The unit the values are stated in.
fn unit(stage: &Stage) -> &'static str {
    match stage.working.kind() {
        crate::state::stimulus_library::definition::StimulusKind::Voltage => "V",
        crate::state::stimulus_library::definition::StimulusKind::Current => "A",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::stimulus_realize::{PreviewTiming, PreviewVariables, SpanChoice};

    /// A From or To field focused and left as it was asks for no window: the
    /// field shows the window's end rounded, and reading that rounding back
    /// as a typed window turned Fit into a window that no longer followed
    /// the stimulus. An end typed anew moves; the other keeps its exact value.
    #[test]
    fn a_window_field_left_as_it_was_changes_nothing() {
        let window = PreviewWindow {
            start: 0.0,
            stop: 0.104_999_99,
            samples: 480,
        };
        let shown = [window.start, window.stop].map(|end| field_text(end, 3));
        assert_eq!(typed_window(&shown, &shown, window), None, "{shown:?}");

        let typed = [shown[0].clone(), "50m".to_owned()];
        assert_eq!(typed_window(&typed, &shown, window), Some((0.0, 0.05)));
        let typed = ["10m".to_owned(), shown[1].clone()];
        assert_eq!(
            typed_window(&typed, &shown, window),
            Some((0.01, window.stop))
        );
        let backwards = ["200m".to_owned(), shown[1].clone()];
        assert_eq!(typed_window(&backwards, &shown, window), None);
    }

    /// A cursor left past what the plot draws reads a dash, and so does the
    /// difference: the value nearest the window's edge is a value at another
    /// time, and a difference taken from it would be a number nobody drew.
    #[test]
    fn a_cursor_outside_the_drawn_window_reads_a_dash() {
        let library = crate::state::stimulus_library::fixtures::library();
        let record = library.by_name("vdd_ramp_1ms").expect("the fixture");
        let realization = StimulusRealization::of(
            record,
            SpanChoice::Fit,
            PreviewTiming::default(),
            &PreviewVariables::none(),
            None,
        );
        let cursors = CursorPair {
            a: Some(2e-3),
            b: Some(1.0),
        };
        let readout = cursor_readout(&realization, cursors, "V", 3).expect("two cursors");
        let parts = readout.split(" \u{b7} ").collect::<Vec<_>>();
        assert_eq!(parts.len(), 3, "{readout}");
        assert!(!parts[0].ends_with('\u{2014}'), "{readout}");
        assert!(parts[1].ends_with(" \u{2014}"), "{readout}");
        assert_eq!(parts[2], "\u{394} \u{2014}", "{readout}");
    }
}
