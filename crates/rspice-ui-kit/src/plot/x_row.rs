//! The row every rectangular plot reads its abscissa from.
//!
//! One grammar, whatever the analysis, as ViVA and ADS draw every
//! rectangular graph in one axis style: the quantity and its unit in the
//! left gutter ("TIME · s", "FREQ · Hz"), bare SI-prefixed values under the
//! plot, each centred on its tick. A waveform
//! stack's shared ruler and a plot standing on its own both paint their
//! tick row here, so the two read alike to the pixel.

use std::sync::Arc;

use egui::{Color32, Galley, Painter, Rangef, Rect, pos2};

use super::{Axis, XScale};
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// The height of the tick row: the values' band under the plot. A ruler
/// that carries more under it (cursor boxes, an overview track) starts them
/// here.
pub const X_AXIS_ROW_HEIGHT: f32 = 17.0;
/// Where the tick values' tops stand below the row's top edge.
const LABEL_TOP: f32 = 3.0;
/// How far a value may run into a column it gives way to and still count
/// as touching it: a box placed a pad clear of a value, its pad taken back
/// off in another sum, lands within rounding of the value's edge.
const TOUCH: f32 = 0.25;
/// The least space between two tick values that are both drawn.
const LABEL_GAP: f32 = 6.0;
/// The gap between the gutter caption and the plot it stands under.
pub const X_CAPTION_GAP: f32 = 8.0;
/// The least space between the gutter caption and the row's left edge.
const CAPTION_EDGE: f32 = 2.0;

/// What the gutter says beside an abscissa's values: the quantity, then the
/// unit. The rule is the vocabulary's, so a printed plot says the same.
pub use rspice_vocabulary::quantity::axis_caption as x_axis_caption;

/// The height of the line under a row's values that a caption too long for
/// the gutter reads on (see [`x_caption_fits_gutter`]).
pub const X_CAPTION_BELOW_HEIGHT: f32 = 12.0;

/// Whether `caption` reads on one line in the gutter between a row's left
/// edge `row_left` and its plot's left edge `plot_left`. One that does not
/// stands under the row's values instead ([`paint_x_caption_below`]), whole,
/// rather than cut to the gutter's width.
pub fn x_caption_fits_gutter(
    painter: &Painter,
    caption: &str,
    row_left: f32,
    plot_left: f32,
) -> bool {
    let column = plot_left - X_CAPTION_GAP - row_left - CAPTION_EDGE;
    let gutter_font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    painter
        .layout_no_wrap(caption.to_owned(), gutter_font, Color32::PLACEHOLDER)
        .size()
        .x
        <= column
}

/// Paint `caption` on the line under the values of the row `row`, centred
/// under the plot spanning `plot`: where a caption too long for the gutter
/// reads in full. Returns where it stands.
pub fn paint_x_caption_below(
    painter: &Painter,
    row: Rect,
    plot: Rangef,
    caption: &str,
    t: &Tokens,
) -> Rect {
    let gutter_font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let galley = painter.layout_no_wrap(caption.to_owned(), gutter_font, t.color.text_faint);
    let left = (plot.center() - galley.size().x * 0.5).max(row.left() + CAPTION_EDGE);
    let top = row.top() + X_AXIS_ROW_HEIGHT + (X_CAPTION_BELOW_HEIGHT - galley.size().y) * 0.5;
    let at = pos2(left, top);
    let placed = Rect::from_min_size(at, galley.size());
    painter.galley(at, galley, t.color.text_faint);
    placed
}

/// An abscissa as its row draws it.
#[derive(Clone, Copy)]
pub struct XAxisRow<'a> {
    /// The ticks of the range the plot above shows.
    pub axis: &'a Axis,
    pub scale: XScale,
    /// The plot's left and right edges, which the values stand between.
    pub plot: Rangef,
    /// The words in the gutter: see [`x_axis_caption`].
    pub caption: &'a str,
    /// Columns a value gives way to, so it never reads as part of a box
    /// standing there (a cursor's value on a ruler).
    pub keep_clear: &'a [Rangef],
}

/// The band a tick row stands on: the panel's fill, with a rule on its top
/// edge where the plot above ends.
pub fn paint_x_axis_band(painter: &Painter, rect: Rect, t: &Tokens) {
    painter.rect_filled(rect, 0.0, t.color.bg_panel);
    painter.hline(
        rect.x_range(),
        rect.top(),
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// Where the values of `row` stand, left to right, as [`paint_x_axis_row`]
/// sets them in a row spanning `span`: the stretches a box sharing the row
/// slides along to stay off, given the row with nothing to keep clear.
pub fn x_axis_value_spans(
    painter: &Painter,
    span: Rangef,
    row: XAxisRow<'_>,
    t: &Tokens,
) -> Vec<Rangef> {
    row_values(painter, span, row, t)
        .into_iter()
        .map(|(left, galley, _)| Rangef::new(left, left + galley.size().x))
        .collect()
}

/// Where the gutter's caption ends: a gap short of the plot, whatever its
/// width, as it is set right-aligned against that edge.
fn caption_right(plot: Rangef) -> f32 {
    plot.min - X_CAPTION_GAP
}

/// The values a row spanning `span` sets, each with its left edge and ink:
/// the offset anchor first when the values are offsets from one, then the
/// tick values, each centred on its tick.
///
/// A value stands on its tick and says that tick's value, or is not drawn.
/// One at the plot's end hangs past its edge, as ViVA's and ADS's end values
/// do, into the room the row has there: up to a value's gap from the
/// gutter's caption on the left (the row's edge where the caption stands
/// elsewhere), up to the row's edge on the right. One that would leave that
/// room, overlap the anchor or a column in `keep_clear` is dropped, never
/// moved. When the values would crowd one another the row names every 2nd,
/// 5th, 10th, 20th... tick, the smallest stride whose values stand clear,
/// counted from zero so 0 is named when it is in range: the values left keep
/// even steps.
fn row_values(
    painter: &Painter,
    across: Rangef,
    row: XAxisRow<'_>,
    t: &Tokens,
) -> Vec<(f32, Arc<Galley>, Color32)> {
    let XAxisRow {
        axis,
        scale,
        plot,
        caption,
        keep_clear,
    } = row;
    let room = Rangef::new(
        if caption.is_empty() {
            across.min + CAPTION_EDGE
        } else {
            (caption_right(plot) + LABEL_GAP).max(across.min + CAPTION_EDGE)
        },
        across.max - CAPTION_EDGE,
    );
    let c = t.color;
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let mut values = Vec::new();
    let mut anchor_right = f32::NEG_INFINITY;
    // Past a certain zoom the values stop being values and become
    // differences from one. The row owes the reader that value: a row
    // reading "−40n … 0 … +40n" with nothing to subtract them from states a
    // window near zero, which is not where the reader is. Stated once, at
    // the head of the row and brighter than the values.
    if let Some(anchor) = axis.offset_anchor() {
        let galley = painter.layout_no_wrap(anchor.to_owned(), font.clone(), c.text);
        anchor_right = plot.min + galley.size().x;
        values.push((plot.min, galley, c.text));
    }
    // Every tick in range, its value centred on it, and whether it can
    // stand there at all. No stub under the frame: the tick's gridline
    // already runs to it and marks the true position.
    let mut ticks = Vec::new();
    for (value, label) in &axis.ticks {
        let fraction = scale.normalize(*value, axis.min, axis.max);
        if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
            continue;
        }
        let x = plot.min + plot.span() * fraction as f32;
        let galley = painter.layout_no_wrap(label.clone(), font.clone(), c.text_dim);
        let left = x - galley.size().x * 0.5;
        let span = Rangef::new(left, left + galley.size().x);
        // A value gives way only to a column it overlaps: one a box slid
        // off it stands clear of by exactly the pad, and keeps its place.
        let kept_clear = keep_clear
            .iter()
            .any(|column| column.min + TOUCH < span.max && span.min + TOUCH < column.max);
        let stands = span.min + TOUCH >= room.min
            && span.max <= room.max + TOUCH
            && span.min >= anchor_right + LABEL_GAP
            && !kept_clear;
        ticks.push((*value, span, galley, stands));
    }
    let places = tick_places(
        &ticks.iter().map(|(value, ..)| *value).collect::<Vec<_>>(),
        axis.tick_step,
        scale,
    );
    let named = |stride: i64| {
        ticks
            .iter()
            .zip(&places)
            .filter(move |((.., stands), place)| *stands && place.rem_euclid(stride) == 0)
            .map(|(tick, _)| tick)
    };
    // A stride wider than the row names one value at most, which stands
    // clear of any other.
    let stride = strides()
        .find(|stride| {
            let spans = named(*stride)
                .map(|(_, span, ..)| *span)
                .collect::<Vec<_>>();
            spans
                .windows(2)
                .all(|pair| pair[1].min >= pair[0].max + LABEL_GAP)
        })
        .unwrap_or(1);
    for (_, span, galley, _) in named(stride) {
        values.push((span.min, Arc::clone(galley), c.text_dim));
    }
    values
}

/// The strides a row thins its values by: every tick, then every 2nd, 5th,
/// 10th, 20th, 50th...
fn strides() -> impl Iterator<Item = i64> {
    (0..18).flat_map(|power| [1, 2, 5].map(|mantissa| mantissa * 10i64.pow(power)))
}

/// Each tick's place along the row in steps of the axis' tick step, counted
/// from zero, so a stride names the multiples of it, 0 among them; by index
/// where the ticks keep no one step (a log axis, ticks set by hand), counted
/// from the tick at 0 where there is one.
fn tick_places(values: &[f64], step: f64, scale: XScale) -> Vec<i64> {
    if scale == XScale::Linear && step > 0.0 && step.is_finite() {
        let places = values.iter().map(|value| value / step).collect::<Vec<_>>();
        if places
            .iter()
            .all(|place| place.abs() < 1e15 && (place - place.round()).abs() < 1e-6)
        {
            return places.iter().map(|place| place.round() as i64).collect();
        }
    }
    let zero = values.iter().position(|value| *value == 0.0).unwrap_or(0) as i64;
    (0..values.len() as i64).map(|index| index - zero).collect()
}

/// Paint `row` into `rect`, whose top edge is the plot's bottom edge and
/// whose left edge is the plot's gutter's, over its band
/// ([`paint_x_axis_band`]): the tick values, the offset anchor
/// when the values are offsets from one, and the caption in the gutter,
/// which breaks at its unit and wraps within `rect` when the gutter is too
/// narrow for one line. Returns where the caption stands.
pub fn paint_x_axis_row(painter: &Painter, rect: Rect, row: XAxisRow<'_>, t: &Tokens) -> Rect {
    // The row is measured from the pixel row its rule lands on, so its
    // values stand the same distance under the rule wherever a layout puts
    // the row's edge between two pixels.
    let ppp = painter.pixels_per_point();
    let top = painter.round_to_pixel_center(rect.top()) - 0.5 / ppp;
    let rect = Rect::from_min_max(pos2(rect.left(), top), rect.max);
    let c = t.color;
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let label_top = rect.top() + LABEL_TOP;
    for (left, galley, ink) in row_values(painter, rect.x_range(), row, t) {
        painter.galley(pos2(left, label_top), galley, ink);
    }
    let XAxisRow { plot, caption, .. } = row;
    // The gutter keeps its width whatever the caption, so every plot keeps
    // one left edge. A caption too long for it breaks at its unit, the
    // quantity over the unit, and a quantity too long for a line wraps
    // within it.
    let gutter_font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let right = caption_right(plot);
    let column = (right - rect.left() - CAPTION_EDGE).max(1.0);
    let one_line = painter.layout_no_wrap(caption.to_owned(), gutter_font.clone(), c.text_faint);
    let caption_top = label_top + font.size * 0.5 - one_line.size().y * 0.5;
    let galley = if one_line.size().x <= column {
        one_line
    } else {
        let line = one_line.size().y.max(1.0);
        let text = caption.rsplit_once(" \u{b7} ").map_or_else(
            || caption.to_owned(),
            |(quantity, unit)| format!("{quantity}\n{unit}"),
        );
        let mut job = egui::text::LayoutJob::simple(text, gutter_font, c.text_faint, column);
        job.halign = egui::Align::RIGHT;
        job.wrap.break_anywhere = true;
        job.wrap.max_rows = (((rect.bottom() - caption_top) / line).floor() as usize).max(1);
        painter.layout_job(job)
    };
    // A left-aligned galley spans 0..width, a right-aligned one -width..0:
    // either way its right end lands on the caption's edge.
    let at = pos2(right - galley.rect.max.x, caption_top);
    let placed = galley.rect.translate(at.to_vec2());
    painter.galley(at, galley, c.text_faint);
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values a row spanning `across` sets over `axis` on a plot spanning
    /// `plot`, its gutter saying `caption`: each tick's value, where its
    /// value's centre stands and where the tick stands.
    fn set(axis: &Axis, across: Rangef, plot: Rangef, caption: &str) -> Vec<(f64, f32, f32)> {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        let mut set = Vec::new();
        let _ = crate::probe::pass(&ctx, egui::RawInput::default(), |ui| {
            let t = Tokens::get(ui.ctx());
            let row = XAxisRow {
                axis,
                scale: XScale::Linear,
                plot,
                caption,
                keep_clear: &[],
            };
            for (left, galley, _) in row_values(ui.painter(), across, row, &t) {
                let (value, _) = axis
                    .ticks
                    .iter()
                    .find(|(_, label)| label.as_str() == galley.text())
                    .expect("a value names a tick");
                let fraction = XScale::Linear.normalize(*value, axis.min, axis.max) as f32;
                set.push((
                    *value,
                    left + galley.size().x * 0.5,
                    plot.min + plot.span() * fraction,
                ));
                assert!(
                    left + TOUCH >= across.min + CAPTION_EDGE
                        && left + galley.size().x <= across.max - CAPTION_EDGE + TOUCH
                );
            }
        });
        set
    }

    /// Each value stands on its tick and says that tick's value; a row too
    /// short for every value names the ticks of one stride, 0 among them.
    #[test]
    fn a_value_stands_on_its_tick_and_the_values_named_keep_even_steps() {
        // A threshold's draws, about ±10 mV, ticked every 2 mV as an
        // inspector's scatter ticks them: a narrow row names fewer ticks.
        let axis = Axis::linear_with(-0.011_61, 0.010_51, "V", 11);
        let step = axis.tick_step;
        let mut strides = Vec::new();
        for width in [150.0, 200.0, 260.0, 400.0, 900.0] {
            let plot = Rangef::new(100.0, 100.0 + width);
            let set = set(&axis, Rangef::new(0.0, plot.max), plot, "vto · V");
            assert!(set.len() >= 2, "{width}: {set:?}");
            for (value, centre, tick) in &set {
                assert!(
                    (centre - tick).abs() <= 1.0,
                    "{width}: {value} at {centre}, its tick at {tick}"
                );
            }
            assert!(
                set.iter().any(|(value, ..)| *value == 0.0),
                "{width}: {set:?}"
            );
            let gaps = set
                .windows(2)
                .map(|pair| ((pair[1].0 - pair[0].0) / step).round() as i64)
                .collect::<Vec<_>>();
            assert!(gaps.iter().all(|gap| *gap == gaps[0]), "{width}: {set:?}");
            assert!([1, 2, 5, 10].contains(&gaps[0]), "{width}: {gaps:?}");
            strides.push(gaps[0]);
        }
        assert!(strides.first() > strides.last(), "{strides:?}");
    }

    /// A value on the plot's very edge hangs past it, on its tick, where the
    /// row has room for it, and is dropped where it has none: at the row's
    /// own edge, or into the gutter's caption.
    #[test]
    fn an_end_value_hangs_past_the_plot_where_the_row_has_room() {
        let axis = Axis::linear(0.0, 300e-9, "s");
        let plot = Rangef::new(100.0, 700.0);
        let ends = |across: Rangef, caption: &str| {
            let set = set(&axis, across, plot, caption);
            for (value, centre, tick) in &set {
                assert!(
                    (centre - tick).abs() <= 1.0,
                    "{value} at {centre}, its tick at {tick}"
                );
            }
            (
                set.iter().any(|(value, ..)| *value == 0.0),
                set.iter().any(|(value, ..)| (value - 300e-9).abs() < 1e-15),
            )
        };
        let wide = Rangef::new(0.0, 800.0);
        assert_eq!(ends(wide, ""), (true, true));
        assert_eq!(ends(wide, "TIME · s"), (false, true));
        assert_eq!(ends(plot, ""), (false, false));
    }
}
