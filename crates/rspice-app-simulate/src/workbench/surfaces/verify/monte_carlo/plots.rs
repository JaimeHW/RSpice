//! The inspector's pictures of one specification's trials, on the shared
//! plot: a histogram under its normal fit, or each trial against the normal
//! quantile it would stand at. Either draws the limits in the failing tone
//! with their failing side washed, and a quantity whose values span decades
//! on a log axis, its fit and its reference line the logarithm's.
//!
//! The axes are the shared plot's, ticks, unit and readout alike, so these
//! read as every plot in the application does.

use egui::{Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use rspice_results::population_statistics::normal_quantile;
use rspice_results::verification::{Row, format_value};

use super::super::histogram::{PageInks, Side};
use super::spark::{Distribution, Inks};
use crate::ui::plot::{self, Axis, InteractionMode, PlotMapper, PlotSpec, XScale};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// Width of a limit's rule and of the mean's: the strongest lines on a plot.
const RULE_W: f32 = 1.5;
/// A trial's dot on the quantile plot.
const DOT_RADIUS: f32 = 2.5;
/// The legend row under a plot, and its swatches.
const LEGEND_H: f32 = 22.0;
const SWATCH_W: f32 = 12.0;
const SWATCH_GAP: f32 = 5.0;
const ENTRY_GAP: f32 = 16.0;

/// The value axis both pictures share: the bins' span, on decades for a log
/// distribution.
fn value_axis(model: &Distribution, unit: &str) -> (Axis, XScale) {
    let (low, high) = model.bins.axis;
    if model.log {
        (
            Axis::log_decades(model.value(low), model.value(high), unit),
            XScale::Log10,
        )
    } else {
        (Axis::linear(low, high, unit), XScale::Linear)
    }
}

/// Wash each limit's failing side and draw its rule.
fn paint_limits(painter: &egui::Painter, mapper: &PlotMapper, model: &Distribution, inks: Inks) {
    let (low, high) = model.bins.axis;
    let x = |at: f64| mapper.x(model.value(at.clamp(low, high)));
    for bound in &model.bins.limits {
        let edge = x(bound.value);
        let zone = match bound.side {
            Side::Floor => mapper.rect.with_max_x(edge),
            Side::Ceiling => mapper.rect.with_min_x(edge),
        };
        painter.rect_filled(zone, 0.0, inks.failing_side);
    }
}

fn paint_limit_rules(
    painter: &egui::Painter,
    mapper: &PlotMapper,
    model: &Distribution,
    inks: Inks,
) {
    let (low, high) = model.bins.axis;
    for bound in &model.bins.limits {
        let at = mapper.x(model.value(bound.value.clamp(low, high))).round() + 0.5;
        painter.vline(at, mapper.rect.y_range(), Stroke::new(RULE_W, inks.limit));
    }
}

/// What a plot's accessible description says of the limits.
fn limits_words(model: &Distribution, unit: &str) -> String {
    model
        .bins
        .limits
        .iter()
        .map(|bound| {
            super::super::histogram::Bound {
                value: model.value(bound.value),
                side: bound.side,
            }
            .tag(unit)
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Draw `model` as a histogram across the rest of `ui`: each bar's failing
/// trials at its foot in the failing wash, the normal fit over the bars, the
/// mean's rule, mean ± 3 standard deviations dotted, and the limits.
pub(super) fn paint_histogram(ui: &mut Ui, row: &Row, model: &Distribution, ground: Color32) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);
    let bins = &model.bins;
    let (low, high) = bins.axis;
    let peak = (0..=48)
        .map(|step| model.fit(low + (high - low) * f64::from(step) / 48.0))
        .fold(0.0, f64::max);
    let top = bins.count_top().max((peak * 1.1).ceil());
    let total = bins.counts.iter().sum::<usize>();
    let failing = bins.failing.iter().sum::<usize>();
    let name = format!("{} histogram", row.name);
    let detail = format!(
        "{total} trials, {failing} failing; limit {}; bin counts {}",
        limits_words(model, &row.unit),
        bins.counts
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let (x_axis, scale) = value_axis(model, &row.unit);
    let mut spec = PlotSpec::new(x_axis, scale, Axis::linear_with(0.0, top, "", 5))
        .accessible_name(&name)
        .accessible_detail(&detail);
    spec.underlay = Some(Box::new(move |painter, mapper| {
        let x = |at: f64| mapper.x(model.value(at));
        paint_limits(painter, mapper, model, inks);
        let bar = |from: usize, to: usize, edge: &[f64]| {
            let left = x(edge[0]).round() + 1.0;
            let right = (x(edge[1]).round() - 1.0).max(left + 1.0);
            Rect::from_min_max(
                pos2(left, mapper.y(to as f64)),
                pos2(right, mapper.y(from as f64)),
            )
        };
        for ((edge, &count), &failing) in bins.edges.windows(2).zip(&bins.counts).zip(&bins.failing)
        {
            if count > failing {
                painter.rect(
                    bar(failing, count, edge),
                    0.0,
                    inks.bar,
                    Stroke::new(1.0, c.text_faint),
                    egui::StrokeKind::Inside,
                );
            }
            if failing > 0 {
                painter.rect(
                    bar(0, failing, edge),
                    0.0,
                    inks.failing_bar,
                    Stroke::new(1.0, inks.limit),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if bins.std_dev > 0.0 {
            let steps = (mapper.rect.width() / 2.0).max(16.0) as usize;
            let curve = (0..=steps)
                .map(|step| {
                    let at = low + (high - low) * step as f64 / steps as f64;
                    pos2(x(at), mapper.y(model.fit(at)))
                })
                .collect::<Vec<_>>();
            painter.add(egui::Shape::line(curve, Stroke::new(1.2, c.text_dim)));
            for side in [-3.0, 3.0] {
                let at = bins.mean + side * bins.std_dev;
                if (low..=high).contains(&at) {
                    let at = x(at).round() + 0.5;
                    painter.extend(egui::Shape::dotted_line(
                        &[pos2(at, mapper.rect.top()), pos2(at, mapper.rect.bottom())],
                        c.text_faint,
                        4.0,
                        0.75,
                    ));
                }
            }
        }
        let mean = x(bins.mean).round() + 0.5;
        painter.vline(mean, mapper.rect.y_range(), Stroke::new(RULE_W, c.text));
        paint_limit_rules(painter, mapper, model, inks);
    }));
    let readout = |value: f64| {
        let bin = model.at(value).and_then(|at| bins.bin_at(at));
        let mut rows = vec![
            (row.name.clone(), format_value(value, &row.unit)),
            (
                "Trials".to_owned(),
                bin.map_or(0, |bin| bins.counts[bin]).to_string(),
            ),
        ];
        if let Some(failing) = bin
            .map(|bin| bins.failing[bin])
            .filter(|failing| *failing > 0)
        {
            rows.push(("Failing".to_owned(), failing.to_string()));
        }
        rows
    };
    show(ui, &spec, ground, &readout);
}

/// Draw each trial against the normal quantile its rank stands at, over the
/// line a normal population of the trials' mean and spread would follow: a
/// straight run of dots reads as normal, a bend as a tail. Failing trials
/// are dots in the failing tone.
pub(super) fn paint_quantile(
    ui: &mut Ui,
    row: &Row,
    model: &Distribution,
    samples: &[(f64, bool)],
    ground: Color32,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);
    let mut placed = samples
        .iter()
        .filter_map(|(value, passing)| Some((model.at(*value)?, *value, *passing)))
        .collect::<Vec<_>>();
    placed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let count = placed.len();
    let scores = (0..count)
        .map(|rank| normal_quantile((rank as f64 + 0.5) / count as f64).unwrap_or(0.0))
        .collect::<Vec<_>>();
    let least = scores.first().copied().unwrap_or(-2.0).min(-2.0) - 0.3;
    let most = scores.last().copied().unwrap_or(2.0).max(2.0) + 0.3;
    let mut y_axis = Axis::linear(least, most, "");
    y_axis.ticks = (least.ceil() as i32..=most.floor() as i32)
        .map(|score| {
            let words = match score {
                0 => "0".to_owned(),
                score if score < 0 => format!("\u{2212}{}\u{03c3}", -score),
                score => format!("{score}\u{03c3}"),
            };
            (f64::from(score), words)
        })
        .collect();
    let failing = placed.iter().filter(|(_, _, passing)| !passing).count();
    let name = format!("{} quantile plot", row.name);
    let detail = format!(
        "{count} trials against a normal population's quantiles, {failing} failing; limit {}",
        limits_words(model, &row.unit)
    );
    let (x_axis, scale) = value_axis(model, &row.unit);
    let mut spec = PlotSpec::new(x_axis, scale, y_axis)
        .accessible_name(&name)
        .accessible_detail(&detail);
    let bins = &model.bins;
    let dots = &placed;
    let scores = &scores;
    spec.underlay = Some(Box::new(move |painter, mapper| {
        paint_limits(painter, mapper, model, inks);
        if bins.std_dev > 0.0 {
            let line = [least, most].map(|score| {
                pos2(
                    mapper.x(model.value(bins.mean + score * bins.std_dev)),
                    mapper.y(score),
                )
            });
            painter.line_segment(line, Stroke::new(1.2, c.text_dim));
        }
        paint_limit_rules(painter, mapper, model, inks);
        for ((_, value, passing), score) in dots.iter().zip(scores) {
            let ink = if *passing { c.text_dim } else { inks.limit };
            painter.circle_filled(pos2(mapper.x(*value), mapper.y(*score)), DOT_RADIUS, ink);
        }
    }));
    let readout = |value: f64| {
        let below = placed.iter().filter(|(_, at, _)| *at <= value).count();
        vec![
            (row.name.clone(), format_value(value, &row.unit)),
            ("At or below".to_owned(), format!("{below} of {count}")),
        ]
    };
    show(ui, &spec, ground, &readout);
}

/// Show `spec` on `ground`: read, never panned or zoomed, since the trials
/// are the sheet's own.
fn show(
    ui: &mut Ui,
    spec: &PlotSpec<'_>,
    ground: Color32,
    readout: &dyn Fn(f64) -> Vec<plot::ReadoutRow>,
) {
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    let _inks = PageInks::wear(ui.ctx(), ground);
    let _ = plot::show(
        ui,
        spec,
        &mut plot::DecimationCache::default(),
        None,
        Some(readout),
    );
}

/// What a legend entry's swatch draws.
#[derive(Debug, Clone, Copy)]
pub(super) enum Swatch {
    /// A bar: its fill and its outline.
    Bar(Color32, Color32),
    /// A line, as a curve is drawn.
    Line(Color32),
    /// A rule standing up, as the mean's is.
    Rule(Color32),
    /// A dotted rule standing up.
    Dotted(Color32),
    /// A trial's dot.
    Dot(Color32),
}

/// The legend row under a plot: each entry's swatch and words, from the
/// panel's inset, clipped where the row ends.
pub(super) fn legend(ui: &mut Ui, entries: &[(Swatch, &str)]) {
    let t = Tokens::get(ui.ctx());
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), LEGEND_H), Sense::hover());
    let painter = ui.painter().with_clip_rect(row);
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let middle = row.center().y;
    let mut x = row.left() + crate::workbench::design_system::PANEL_INSET;
    for (swatch, words) in entries {
        let room = Rect::from_center_size(
            pos2(x + SWATCH_W * 0.5, middle),
            vec2(SWATCH_W, SWATCH_W - 2.0),
        );
        match *swatch {
            Swatch::Bar(fill, edge) => {
                painter.rect(
                    room,
                    0.0,
                    fill,
                    Stroke::new(1.0, edge),
                    egui::StrokeKind::Inside,
                );
            }
            Swatch::Line(ink) => {
                painter.hline(room.x_range(), middle, Stroke::new(1.2, ink));
            }
            Swatch::Rule(ink) => {
                painter.vline(room.center().x, room.y_range(), Stroke::new(RULE_W, ink));
            }
            Swatch::Dotted(ink) => {
                painter.extend(egui::Shape::dotted_line(
                    &[
                        pos2(room.center().x, room.top()),
                        pos2(room.center().x, room.bottom()),
                    ],
                    ink,
                    3.0,
                    0.75,
                ));
            }
            Swatch::Dot(ink) => {
                painter.circle_filled(room.center(), DOT_RADIUS, ink);
            }
        }
        x += SWATCH_W + SWATCH_GAP;
        let galley = painter.layout_no_wrap((*words).to_owned(), font.clone(), t.color.text_dim);
        let width = galley.size().x;
        painter.galley(
            pos2(x, middle - galley.size().y * 0.5),
            galley,
            t.color.text_dim,
        );
        x += width + ENTRY_GAP;
    }
}
