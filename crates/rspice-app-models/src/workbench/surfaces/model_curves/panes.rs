//! The panes of an answer: for each plot the bench draws, a legend on a row
//! of its own and the plot under it, in the look every Results plot has.
//! A curve the engine could not solve is said in the plot, where it would
//! have been drawn; datasheet points are drawn over the curve they plot,
//! with how far the curve lies from them.

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_simulation::model_curves::{
    Curve, CurveAxis, CurveData, CurvePane, CurveSet, DatasheetPoints, fit_error_percent,
};
use rspice_ui_kit::plot::{
    self, Axis, DecimationCache, InteractionMode, PlotSpec, ReadoutRow, Trace, XScale, fmt_reading,
};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// The legend row's height.
const LEGEND_H: f32 = 22.0;
/// A legend swatch's length.
const SWATCH_W: f32 = 14.0;
/// The figures a reading is given to.
const DIGITS: usize = 4;
/// The radius of a datasheet point's ring.
const POINT_R: f32 = 3.0;

/// One curve of a pane as it is drawn: its words, its ink, its values or
/// why it has none.
struct Drawn<'a> {
    label: String,
    ink: Color32,
    curve: &'a Curve,
}

/// Every pane of `set`, sharing the room left in `ui` equally.
pub(super) fn show_panes(ui: &mut Ui, set: &CurveSet, datasheet: &[DatasheetPoints]) {
    let mut temperatures = set
        .panes
        .iter()
        .flat_map(|pane| {
            pane.curves
                .iter()
                .filter_map(|curve| curve.label.temperature)
        })
        .map(f64::to_bits)
        .collect::<Vec<_>>();
    temperatures.sort_unstable();
    temperatures.dedup();
    let several_temperatures = temperatures.len() > 1;
    // Where nothing drew, each cause is said once, not once a pane.
    let curves = set.panes.iter().flat_map(|pane| &pane.curves);
    if curves.clone().next().is_some() && curves.clone().all(|curve| curve.outcome.is_err()) {
        message(
            ui,
            &causes(curves).join(
                "
",
            ),
            true,
        );
        return;
    }
    let count = set.panes.len().max(1) as f32;
    let height = (ui.available_height() / count).floor();
    for (index, pane) in set.panes.iter().enumerate() {
        let sheet = datasheet
            .iter()
            .filter(|points| points.fixture == set.fixture && points.pane == index)
            .collect::<Vec<_>>();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(ui.clip_rect().intersect(rect));
        show_pane(&mut child, pane, &sheet, several_temperatures);
    }
}

/// What a curve is called in its legend: the quantity it plots where the
/// pane plots several, its family value, and its temperature where the
/// answer was drawn at several.
pub(super) fn curve_label(pane: &CurvePane, curve: &Curve, several_temperatures: bool) -> String {
    let mut words = Vec::new();
    if let Some(series) = &curve.label.series {
        words.push(series.clone());
    }
    if let (Some(step), Some((quantity, unit))) = (curve.label.step, &pane.step) {
        words.push(format!("{quantity} {}", fmt_reading(step, unit, DIGITS)));
    }
    if several_temperatures && let Some(temperature) = curve.label.temperature {
        words.push(fmt_reading(temperature, "°C", DIGITS));
    }
    if words.is_empty() {
        pane.y.quantity.clone()
    } else {
        words.join(" · ")
    }
}

fn show_pane(
    ui: &mut Ui,
    pane: &CurvePane,
    sheet: &[&DatasheetPoints],
    several_temperatures: bool,
) {
    let t = Tokens::get(ui.ctx());
    let drawn = pane
        .curves
        .iter()
        .enumerate()
        .map(|(at, curve)| Drawn {
            label: curve_label(pane, curve, several_temperatures),
            ink: if curve.outcome.is_ok() {
                t.color.traces[at % t.color.traces.len()]
            } else {
                t.color.err
            },
            curve,
        })
        .collect::<Vec<_>>();
    let fits = sheet
        .iter()
        .map(|points| {
            let matched = drawn.iter().find(|drawn| plots(drawn.curve, points))?;
            let data = matched.curve.outcome.as_ref().ok()?;
            Some((
                matched.ink,
                fit_error_percent(data, &points.x, &points.y, pane.x.log)?,
            ))
        })
        .collect::<Vec<_>>();
    legend(ui, &drawn, sheet, &fits);

    let data = drawn
        .iter()
        .filter_map(|drawn| drawn.curve.outcome.as_ref().ok().map(|data| (drawn, data)))
        .collect::<Vec<_>>();
    // A pane none of whose curves drew has no axes to draw: it says why.
    if data.is_empty() {
        message(
            ui,
            &causes(drawn.iter().map(|drawn| drawn.curve)).join(
                "
",
            ),
            true,
        );
        return;
    }
    let xs = data
        .iter()
        .flat_map(|(_, data)| data.x.iter().copied())
        .chain(sheet.iter().flat_map(|points| points.x.iter().copied()));
    let ys = data
        .iter()
        .flat_map(|(_, data)| data.y.iter().copied())
        .chain(sheet.iter().flat_map(|points| points.y.iter().copied()));
    let x_axis = axis(&pane.x, span(xs, pane.x.log), false);
    let y_axis = axis(&pane.y, span(ys, pane.y.log), true);
    let x_scale = if pane.x.log {
        XScale::Log10
    } else {
        XScale::Linear
    };
    let name = format!("{} against {}", pane.y.quantity, pane.x.quantity);
    let mut spec = PlotSpec::new(x_axis, x_scale, y_axis).accessible_name(&name);
    if pane.y.log {
        spec = spec.with_log_y();
    }
    for (drawn, data) in &data {
        spec.traces.push(Trace::new(&data.x, &data.y, drawn.ink));
    }
    let failures = drawn
        .iter()
        .filter_map(|drawn| {
            drawn
                .curve
                .outcome
                .as_ref()
                .err()
                .map(|message| format!("{}: {message}", drawn.label))
        })
        .collect::<Vec<_>>();
    let rings = sheet
        .iter()
        .map(|points| {
            let ink = drawn
                .iter()
                .find(|drawn| plots(drawn.curve, points))
                .map_or(t.color.text, |drawn| drawn.ink);
            (ink, *points)
        })
        .collect::<Vec<_>>();
    let (y_min, y_max, y_log) = (spec.y.min, spec.y.max, pane.y.log);
    let err = t.color.err;
    spec.underlay = Some(Box::new(move |painter, mapper| {
        let y_at = |value: f64| {
            if y_log {
                let fraction = (value.log10() - y_min.log10()) / (y_max.log10() - y_min.log10());
                mapper.rect.bottom() - fraction as f32 * mapper.rect.height()
            } else {
                mapper.y(value)
            }
        };
        for (ink, points) in &rings {
            for (&x, &y) in points.x.iter().zip(&points.y) {
                if y_log && y <= 0.0 {
                    continue;
                }
                painter.circle_stroke(pos2(mapper.x(x), y_at(y)), POINT_R, Stroke::new(1.2, *ink));
            }
        }
        // A failed curve says why where it would have been drawn.
        let font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let mut top = mapper.rect.top() + 6.0;
        for failure in &failures {
            let galley = painter.layout(
                failure.clone(),
                font.clone(),
                err,
                (mapper.rect.width() - 16.0).max(40.0),
            );
            let height = galley.size().y;
            painter.galley(pos2(mapper.rect.left() + 8.0, top), galley, err);
            top += height + 4.0;
        }
    }));
    let x_unit = pane.x.unit.clone();
    let y_unit = pane.y.unit.clone();
    let x_quantity = pane.x.quantity.clone();
    let readout = |x: f64| -> Vec<ReadoutRow> {
        let mut rows = vec![(x_quantity.clone(), fmt_reading(x, &x_unit, DIGITS))];
        rows.extend(data.iter().filter_map(|(drawn, data)| {
            value_at(data, x).map(|y| (drawn.label.clone(), fmt_reading(y, &y_unit, DIGITS)))
        }));
        rows
    };
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    plot::show(
        ui,
        &spec,
        &mut DecimationCache::default(),
        None,
        Some(&readout),
    );
}

/// Whether `points` were read off the datasheet's curve `curve` draws.
fn plots(curve: &Curve, points: &DatasheetPoints) -> bool {
    let same = |left: Option<f64>, right: Option<f64>| match (left, right) {
        (Some(left), Some(right)) => (left - right).abs() <= 1.0e-9 * left.abs().max(right.abs()),
        (None, None) => true,
        _ => false,
    };
    curve.label.series == points.series
        && same(curve.label.step, points.step)
        && (points.temperature.is_none() || same(curve.label.temperature, points.temperature))
}

/// The value `data` passes through at `x`, between the points either side.
fn value_at(data: &CurveData, x: f64) -> Option<f64> {
    data.x
        .windows(2)
        .zip(data.y.windows(2))
        .find_map(|(xs, ys)| {
            let (low, high) = if xs[0] <= xs[1] {
                (xs[0], xs[1])
            } else {
                (xs[1], xs[0])
            };
            if x < low || x > high {
                return None;
            }
            if xs[1] == xs[0] {
                return Some(ys[0]);
            }
            Some(ys[0] + (ys[1] - ys[0]) * (x - xs[0]) / (xs[1] - xs[0]))
        })
}

/// The span `values` cover: on decades, the whole decades around the
/// values above zero; else the values' own span. A span with nothing in it
/// is a unit one.
fn span(values: impl Iterator<Item = f64>, log: bool) -> (f64, f64) {
    let (low, high) = values
        .filter(|value| value.is_finite() && (!log || *value > 0.0))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    if !low.is_finite() {
        return if log { (1.0, 10.0) } else { (0.0, 1.0) };
    }
    if log {
        let low = 10f64.powf(low.log10().floor());
        let high = 10f64.powf(high.log10().ceil());
        return (low, if high > low { high } else { low * 10.0 });
    }
    if high > low {
        (low, high)
    } else {
        let pad = if high == 0.0 { 1.0 } else { high.abs() * 0.1 };
        (low - pad, high + pad)
    }
}

/// An axis over `span`: the quantity is its caption, the unit is stated once.
/// A value axis takes room above and below its curves; a swept one spans the
/// sweep exactly.
fn axis(axis: &CurveAxis, span: (f64, f64), value: bool) -> Axis {
    let built = if axis.log {
        Axis::log_decades(span.0, span.1, axis.unit.clone())
    } else if value {
        let (low, high) = plot::padded_fit(span);
        Axis::linear(low, high, axis.unit.clone())
    } else {
        Axis::linear(span.0, span.1, axis.unit.clone())
    };
    built.with_label(axis.quantity.clone())
}

/// The legend row: each curve's swatch and words, then the datasheet's,
/// from the pane's inset; what does not fit is counted at the row's end.
fn legend(
    ui: &mut Ui,
    drawn: &[Drawn<'_>],
    sheet: &[&DatasheetPoints],
    fits: &[Option<(Color32, f64)>],
) {
    let t = Tokens::get(ui.ctx());
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), LEGEND_H), Sense::hover());
    let painter = ui.painter().with_clip_rect(row);
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let middle = row.center().y;
    let mut x = row.left() + 8.0;
    let mut entries = drawn
        .iter()
        .map(|drawn| {
            let words = if drawn.curve.outcome.is_ok() {
                drawn.label.clone()
            } else {
                format!("{} \u{2014} not drawn", drawn.label)
            };
            (Swatch::Line(drawn.ink), words)
        })
        .collect::<Vec<_>>();
    for fit in fits.iter().take(sheet.len()) {
        let ink = fit.map_or(t.color.text, |(ink, _)| ink);
        let words = match fit {
            Some((_, error)) => format!("Datasheet · fit {error:.1} %"),
            None => "Datasheet".to_owned(),
        };
        entries.push((Swatch::Ring(ink), words));
    }
    let total = entries.len();
    for (shown, (swatch, words)) in entries.into_iter().enumerate() {
        let galley = painter.layout_no_wrap(words, font.clone(), t.color.text_dim);
        let width = SWATCH_W + 4.0 + galley.size().x;
        let rest = total - shown;
        let more = (rest > 1).then(|| {
            painter.layout_no_wrap(format!("+{}", rest), font.clone(), t.color.text_faint)
        });
        let reserve = more.as_ref().map_or(0.0, |more| more.size().x + 12.0);
        if x + width + reserve > row.right() - 8.0 && shown > 0 {
            let more = painter.layout_no_wrap(format!("+{rest}"), font.clone(), t.color.text_faint);
            painter.galley(
                pos2(x, middle - more.size().y * 0.5),
                more,
                t.color.text_faint,
            );
            break;
        }
        let swatch_rect = Rect::from_min_size(pos2(x, middle - 4.0), vec2(SWATCH_W, 8.0));
        swatch.paint(&painter, swatch_rect);
        x += SWATCH_W + 4.0;
        painter.galley(
            pos2(x, middle - galley.size().y * 0.5),
            galley.clone(),
            t.color.text_dim,
        );
        x += galley.size().x + 12.0;
    }
}

/// What a legend entry's swatch draws.
#[derive(Debug, Clone, Copy)]
enum Swatch {
    /// A curve's line.
    Line(Color32),
    /// A datasheet point's ring.
    Ring(Color32),
}

impl Swatch {
    fn paint(self, painter: &egui::Painter, rect: Rect) {
        match self {
            Self::Line(ink) => {
                painter.hline(rect.x_range(), rect.center().y, Stroke::new(1.8, ink));
            }
            Self::Ring(ink) => {
                painter.circle_stroke(rect.center(), POINT_R, Stroke::new(1.2, ink));
            }
        }
    }
}

/// Why `curves` were not drawn, each cause once.
fn causes<'a>(curves: impl Iterator<Item = &'a Curve>) -> Vec<&'a str> {
    let mut causes = Vec::new();
    for curve in curves {
        if let Err(cause) = &curve.outcome
            && !causes.contains(&cause.as_str())
        {
            causes.push(cause.as_str());
        }
    }
    causes
}

/// `text` where the panes would be, for an answer with nothing to draw: in
/// the error tone where it says why a curve was not drawn.
pub(super) fn message(ui: &mut Ui, text: &str, error: bool) {
    let t = Tokens::get(ui.ctx());
    let ink = if error { t.color.err } else { t.color.text_dim };
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    let galley = ui.painter().layout(
        text.to_owned(),
        theme::sans(tokens::FS_2, FontWeight::Regular),
        ink,
        (rect.width() - 48.0).clamp(80.0, 560.0),
    );
    let at = rect.center() - galley.size() * 0.5;
    ui.painter().galley(Pos2::new(at.x, at.y), galley, ink);
}
