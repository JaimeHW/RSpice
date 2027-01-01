//! The inspector's pictures of one specification's trials, on the shared
//! plot: a histogram under its normal fit, or each trial against the normal
//! quantile it would stand at. Either draws the limits in the failing tone
//! with their failing side washed, and a quantity whose values span decades
//! on a log axis, its fit and its reference line the logarithm's.
//!
//! The axes are the shared plot's, ticks, unit and readout alike, so these
//! read as every plot in the application does.

use egui::{Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use rspice_results::number_format::grouped_count;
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
/// Width of the chosen trial's tick: thin, under the rules it may cross.
const MARK_W: f32 = 1.0;
/// The legend row under a plot, and its swatches.
const LEGEND_H: f32 = 22.0;
const SWATCH_W: f32 = 10.0;
const SWATCH_GAP: f32 = 4.0;
const ENTRY_GAP: f32 = 12.0;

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
/// mean's rule, mean ± 3 standard deviations dotted, the limits, and the
/// chosen trial's value `mark` as a thin tick in the selection's amber; the
/// bar `picked` stands in the selection's wash, as a table's selected row
/// does. Returns the bar the reader pressed, when it holds a trial.
pub(super) fn paint_histogram(
    ui: &mut Ui,
    row: &Row,
    model: &Distribution,
    (mark, picked, ground): (Option<f64>, Option<usize>, Color32),
) -> Option<usize> {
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
        "{} trials, {} failing; limit {}; bin counts {}",
        grouped_count(total),
        grouped_count(failing),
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
        if let Some(bin) = picked.filter(|bin| bins.counts.get(*bin).is_some_and(|n| *n > 0)) {
            let column = Rect::from_x_y_ranges(
                x(bins.edges[bin]).round()..=x(bins.edges[bin + 1]).round(),
                mapper.rect.y_range(),
            );
            painter.rect_filled(column, 0.0, c.accent_dim);
        }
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
        if let Some(at) = mark.and_then(|value| model.at(value)) {
            let at = x(at.clamp(low, high)).round() + 0.5;
            painter.vline(at, mapper.rect.y_range(), Stroke::new(MARK_W, c.accent));
        }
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
    show(ui, &spec, ground, &readout)
        .and_then(|value| model.at(value))
        .and_then(|at| bins.bin_at(at))
        .filter(|bin| bins.counts[*bin] > 0)
}

/// One trial in a quantile plot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Ranked {
    pub(super) value: f64,
    pub(super) passing: bool,
    /// The normal quantile its rank stands at.
    pub(super) score: f64,
}

/// The trials of `samples` that `model` can place, the least value first,
/// each with the normal quantile its rank stands at.
pub(super) fn ranked(model: &Distribution, samples: &[(f64, bool)]) -> Vec<Ranked> {
    let mut placed = samples
        .iter()
        .filter_map(|(value, passing)| Some((model.at(*value)?, *value, *passing)))
        .collect::<Vec<_>>();
    placed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let count = placed.len() as f64;
    placed
        .into_iter()
        .enumerate()
        .map(|(rank, (_, value, passing))| Ranked {
            value,
            passing,
            score: normal_quantile((rank as f64 + 0.5) / count).unwrap_or(0.0),
        })
        .collect()
}

/// Draw each of `trials` against the normal quantile its rank stands at,
/// over the line a normal population of the trials' mean and spread would
/// follow: a straight run of dots reads as normal, a bend as a tail. Failing
/// trials are dots in the failing tone.
pub(super) fn paint_quantile(
    ui: &mut Ui,
    row: &Row,
    model: &Distribution,
    trials: &[Ranked],
    ground: Color32,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);
    let count = trials.len();
    let least = trials.first().map_or(-2.0, |first| first.score.min(-2.0)) - 0.3;
    let most = trials.last().map_or(2.0, |last| last.score.max(2.0)) + 0.3;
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
    let failing = trials.iter().filter(|trial| !trial.passing).count();
    let name = format!("{} quantile plot", row.name);
    let detail = format!(
        "{} trials against a normal population's quantiles, {} failing; limit {}",
        grouped_count(count),
        grouped_count(failing),
        limits_words(model, &row.unit)
    );
    let (x_axis, scale) = value_axis(model, &row.unit);
    let mut spec = PlotSpec::new(x_axis, scale, y_axis)
        .accessible_name(&name)
        .accessible_detail(&detail);
    let bins = &model.bins;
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
        for trial in trials {
            let ink = if trial.passing {
                c.text_dim
            } else {
                inks.limit
            };
            let at = pos2(mapper.x(trial.value), mapper.y(trial.score));
            painter.circle_filled(at, DOT_RADIUS, ink);
        }
    }));
    let readout = |value: f64| {
        let below = trials.partition_point(|trial| trial.value <= value);
        vec![
            (row.name.clone(), format_value(value, &row.unit)),
            ("At or below".to_owned(), format!("{below} of {count}")),
        ]
    };
    let _ = show(ui, &spec, ground, &readout);
}

/// Show `spec` on `ground`: read, never panned or zoomed, since the trials
/// are the sheet's own. Returns where on the X axis the reader pressed.
fn show(
    ui: &mut Ui,
    spec: &PlotSpec<'_>,
    ground: Color32,
    readout: &dyn Fn(f64) -> Vec<plot::ReadoutRow>,
) -> Option<f64> {
    plot::set_interaction_mode(ui.ctx(), InteractionMode::Select);
    let _inks = PageInks::wear(ui.ctx(), ground);
    plot::show(
        ui,
        spec,
        &mut plot::DecimationCache::default(),
        None,
        Some(readout),
    )
    .clicked_x
}

/// A figure to four significant digits with no prefix, its minus sign the
/// typeset one: `0.01240`, `−3.150`, `1240`.
pub(super) fn significant(value: f64) -> String {
    let places = if value == 0.0 || !value.is_finite() {
        3
    } else {
        (3 - value.abs().log10().floor() as i32).clamp(0, 9) as usize
    };
    let text = format!("{value:.places$}");
    match text.strip_prefix('-') {
        Some(magnitude) => format!("\u{2212}{magnitude}"),
        None => text,
    }
}

/// The prefixed unit `value` is spelled in, and how many base units one of
/// it holds: (`kHz`, 1000) for 178.9 kHz.
pub(super) fn prefixed_unit(value: f64, unit: &str) -> (String, f64) {
    let spelled = format_value(value, unit);
    match spelled.rsplit_once(' ') {
        Some((number, prefixed)) if !unit.is_empty() => number
            .replace('\u{2212}', "-")
            .parse::<f64>()
            .ok()
            .filter(|number| *number != 0.0 && number.is_finite())
            .map_or_else(
                || (unit.to_owned(), 1.0),
                |number| (prefixed.to_owned(), value / number),
            ),
        _ => (unit.to_owned(), 1.0),
    }
}

/// What a running statistic is, as its plot names it and reads it out.
#[derive(Debug, Clone, Copy)]
pub(super) struct TrendSpec<'a> {
    /// What the plot follows, as its readout names it: `Yield`, `Mean`.
    pub(super) name: &'a str,
    /// The unit of the values: `%` for a yield.
    pub(super) unit: &'a str,
    /// The yield target, drawn as a dashed line, in the values' unit.
    pub(super) target: Option<f64>,
}

/// Draw a running statistic against the trials read: its interval as a
/// band, its value as a line over it, and the target dashed.
pub(super) fn paint_trend(
    ui: &mut Ui,
    spec: TrendSpec<'_>,
    trend: &[super::explore::TrendPoint],
    ground: Color32,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);
    let Some(last) = trend.last() else {
        return;
    };
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for point in trend {
        let (from, to) = point.band.unwrap_or((point.value, point.value));
        low = low.min(from.min(point.value));
        high = high.max(to.max(point.value));
    }
    if let Some(target) = spec.target {
        low = low.min(target);
        high = high.max(target);
    }
    if spec.unit == "%" {
        high = high.min(100.0);
        low = low.max(0.0);
    }
    if high.partial_cmp(&low) != Some(std::cmp::Ordering::Greater) {
        let half = low.abs().max(1.0) * 0.05;
        low -= half;
        high += half;
    }
    // A yield never reads past 0 or 100 %: its scale stops there, so a
    // value on either bound stands on the frame and is named flush to it.
    let pad = (high - low) * 0.06;
    let (bottom, top) = if spec.unit == "%" {
        ((low - pad).max(0.0), (high + pad).min(100.0))
    } else {
        (low - pad, high + pad)
    };
    let first = trend[0].trials as f64;
    let end = (last.trials as f64).max(first + 1.0);
    let name = format!("{} against trial count", spec.name);
    let detail = format!(
        "{} after {} trials: {}",
        spec.name,
        grouped_count(last.trials),
        format_value(last.value, spec.unit)
    );
    let x_axis = Axis::linear_with(first, end, "", 5).with_label("Trials");
    let mut plot = PlotSpec::new(
        x_axis,
        XScale::Linear,
        Axis::linear_with(bottom, top, spec.unit, 4),
    )
    .accessible_name(&name)
    .accessible_detail(&detail);
    let band_ink = inks.bar.gamma_multiply(0.55);
    plot.underlay = Some(Box::new(move |painter, mapper| {
        // The band as one strip of quads, each step a trapezoid.
        let edges = trend
            .iter()
            .filter_map(|point| {
                let (from, to) = point.band?;
                let x = mapper.x(point.trials as f64);
                Some((pos2(x, mapper.y(to)), pos2(x, mapper.y(from))))
            })
            .collect::<Vec<_>>();
        let mut mesh = egui::Mesh::default();
        for (upper, lower) in &edges {
            mesh.colored_vertex(*upper, band_ink);
            mesh.colored_vertex(*lower, band_ink);
        }
        for step in 1..edges.len() as u32 {
            let at = 2 * step;
            mesh.add_triangle(at - 2, at - 1, at);
            mesh.add_triangle(at - 1, at, at + 1);
        }
        painter.add(mesh);
        if let Some(target) = spec.target {
            let y = mapper.y(target).round() + 0.5;
            painter.extend(egui::Shape::dashed_line(
                &[pos2(mapper.rect.left(), y), pos2(mapper.rect.right(), y)],
                Stroke::new(1.0, inks.limit),
                5.0,
                3.0,
            ));
        }
        let line = trend
            .iter()
            .map(|point| pos2(mapper.x(point.trials as f64), mapper.y(point.value)))
            .collect::<Vec<_>>();
        painter.add(egui::Shape::line(line, Stroke::new(1.2, c.text)));
    }));
    let readout = |at: f64| {
        let trials = at.round().max(first) as usize;
        let point = trend
            .iter()
            .rev()
            .find(|point| point.trials <= trials)
            .unwrap_or(&trend[0]);
        let mut rows = vec![
            ("Trials".to_owned(), point.trials.to_string()),
            (spec.name.to_owned(), format_value(point.value, spec.unit)),
        ];
        if let Some((from, to)) = point.band {
            rows.push((
                "Interval".to_owned(),
                format!(
                    "{} \u{2013} {}",
                    format_value(from, spec.unit),
                    format_value(to, spec.unit)
                ),
            ));
        }
        rows
    };
    let _ = show(ui, &plot, ground, &readout);
}

/// One specification drawn against another, trial by trial.
#[derive(Debug, Clone, Copy)]
pub(super) struct ScatterSpec<'a> {
    /// The chosen specification, on the Y axis, and whether its axis is the
    /// logarithm's.
    pub(super) y: (&'a Row, bool),
    /// The specification it moves with, on the X axis.
    pub(super) x: (&'a Row, bool),
}

/// An axis over `values` (logarithms when `log`), with a margin: decades
/// for a log X, and for a log Y the decades as ticks of a linear axis over
/// the logarithms, since a plot's Y axis is linear.
fn scatter_axis(values: impl Iterator<Item = f64>, unit: &str, log: bool, y: bool) -> Axis {
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for value in values {
        low = low.min(value);
        high = high.max(value);
    }
    if high.partial_cmp(&low) != Some(std::cmp::Ordering::Greater) {
        let half = low.abs().max(1.0) * 0.05;
        low -= half;
        high += half;
    }
    let pad = (high - low) * 0.06;
    let (low, high) = (low - pad, high + pad);
    match (log, y) {
        (false, _) => Axis::linear(low, high, unit),
        (true, false) => Axis::log_decades(10f64.powf(low), 10f64.powf(high), unit),
        (true, true) => {
            let mut axis = Axis::linear(low, high, "");
            axis.ticks = (low.ceil() as i32..=high.floor() as i32)
                .map(|decade| (f64::from(decade), format_value(10f64.powi(decade), unit)))
                .collect();
            axis
        }
    }
}

/// What the fitted line's legend entry says: `Fit r = +0.82, 12.40 dB/MHz`,
/// the slope in Y's unit per X's, or `slope 1.234` where either is drawn on
/// its logarithm.
pub(super) fn fit_words(
    spec: ScatterSpec<'_>,
    r: f64,
    slope: Option<f64>,
    middle: (f64, f64),
) -> String {
    let sign = if r < 0.0 { '\u{2212}' } else { '+' };
    let mut words = format!("Fit r = {sign}{:.2}", r.abs());
    if let Some(slope) = slope {
        let ((y_row, y_log), (x_row, x_log)) = (spec.y, spec.x);
        if y_log || x_log || x_row.unit.is_empty() {
            words.push_str(&format!(", slope {}", significant(slope)));
        } else {
            let (y_unit, y_scale) = prefixed_unit(middle.0, &y_row.unit);
            words.push_str(&format!(
                ", {}",
                slope_words(slope / y_scale, &y_unit, &x_row.unit)
            ));
        }
    }
    words
}

/// A slope of `per_unit` `y_unit` for each of X's `unit`, spelled per the
/// prefix of X's unit that puts its figure from 1 to 1000 where the unit
/// takes prefixes: `-31.95 dB/MHz`, not `-0.03195 dB/kHz`.
pub(super) fn slope_words(per_unit: f64, y_unit: &str, unit: &str) -> String {
    const PREFIXES: [(&str, i32); 10] = [
        ("f", -15),
        ("p", -12),
        ("n", -9),
        ("\u{b5}", -6),
        ("m", -3),
        ("", 0),
        ("k", 3),
        ("M", 6),
        ("G", 9),
        ("T", 12),
    ];
    let (base, _) = prefixed_unit(1.0, unit);
    let prefixable = prefixed_unit(1.0e3, unit).0 == format!("k{base}");
    let chosen = PREFIXES
        .iter()
        .filter(|_| prefixable)
        .map(|(prefix, exponent)| (*prefix, per_unit * 10f64.powi(*exponent)))
        .find(|(_, shown)| (1.0..1000.0).contains(&shown.abs()));
    match chosen {
        Some((prefix, shown)) => format!("{} {y_unit}/{prefix}{base}", significant(shown)),
        None => format!("{} {y_unit}/{base}", significant(per_unit)),
    }
}

/// One axis of a scatter: what it is named and measured in, whether it is
/// drawn on its logarithm, and the limits standing on it, each at its place
/// on the axis with its failing side.
#[derive(Debug, Clone)]
pub(super) struct ScatterSide<'a> {
    pub(super) name: &'a str,
    pub(super) unit: &'a str,
    pub(super) log: bool,
    pub(super) bounds: Vec<(f64, Side)>,
}

impl<'a> ScatterSide<'a> {
    /// The axis of a specification's values, its limits on it.
    pub(super) fn of_row(row: &'a Row, log: bool) -> Self {
        Self {
            name: &row.name,
            unit: &row.unit,
            log,
            bounds: super::spark::bounds_of(row)
                .into_iter()
                .filter_map(|bound| {
                    let at = if log {
                        (bound.value > 0.0).then(|| bound.value.log10())?
                    } else {
                        bound.value
                    };
                    Some((at, bound.side))
                })
                .collect(),
        }
    }
}

/// Draw `pairs` (Y, X, failing) of two specifications: each limit's failing
/// side washed and its rule drawn, X's standing and Y's lying, every trial a
/// dot in the failing tone where it fails either, and the least-squares
/// line `fit` (slope, value at zero) over them.
pub(super) fn paint_scatter(
    ui: &mut Ui,
    spec: ScatterSpec<'_>,
    pairs: &[(f64, f64, bool)],
    fit: Option<(f64, f64)>,
    ground: Color32,
) {
    let ((y_row, y_log), (x_row, x_log)) = (spec.y, spec.x);
    paint_scatter_sides(
        ui,
        (
            ScatterSide::of_row(y_row, y_log),
            ScatterSide::of_row(x_row, x_log),
        ),
        pairs,
        fit,
        ground,
    );
}

/// Draw `pairs` (Y, X, failing) on the axes `y` and `x`: each limit's
/// failing side washed and its rule drawn, X's standing and Y's lying, every
/// pair a dot in the failing tone where it fails, and the least-squares line
/// `fit` (slope, value at zero, at the axes' places) over them.
pub(super) fn paint_scatter_sides(
    ui: &mut Ui,
    (y, x): (ScatterSide<'_>, ScatterSide<'_>),
    pairs: &[(f64, f64, bool)],
    fit: Option<(f64, f64)>,
    ground: Color32,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);
    let (y_log, x_log) = (y.log, x.log);
    let (y_bounds, x_bounds) = (y.bounds, x.bounds);
    let x_axis = scatter_axis(
        pairs
            .iter()
            .map(|(_, x, _)| *x)
            .chain(x_bounds.iter().map(|(at, _)| *at)),
        x.unit,
        x_log,
        false,
    )
    .with_label(x.name);
    let y_axis = scatter_axis(
        pairs
            .iter()
            .map(|(y, _, _)| *y)
            .chain(y_bounds.iter().map(|(at, _)| *at)),
        y.unit,
        y_log,
        true,
    );
    let x_value = move |at: f64| if x_log { 10f64.powf(at) } else { at };
    let name = format!("{} against {}", y.name, x.name);
    let failing = pairs.iter().filter(|(_, _, failing)| *failing).count();
    let detail = format!(
        "{} trials, {} failing",
        grouped_count(pairs.len()),
        grouped_count(failing)
    );
    let scale = if x_log { XScale::Log10 } else { XScale::Linear };
    let mut plot = PlotSpec::new(x_axis.clone(), scale, y_axis.clone())
        .accessible_name(&name)
        .accessible_detail(&detail);
    let (x_span, y_span) = ((x_axis.min, x_axis.max), (y_axis.min, y_axis.max));
    let x_span = if x_log {
        (x_span.0.log10(), x_span.1.log10())
    } else {
        x_span
    };
    let (x_bounds, y_bounds) = (&x_bounds, &y_bounds);
    plot.underlay = Some(Box::new(move |painter, mapper| {
        let x = |at: f64| mapper.x(x_value(at.clamp(x_span.0, x_span.1)));
        let y = |at: f64| mapper.y(at.clamp(y_span.0, y_span.1));
        for (at, side) in x_bounds {
            let edge = x(*at);
            let zone = match side {
                Side::Floor => mapper.rect.with_max_x(edge),
                Side::Ceiling => mapper.rect.with_min_x(edge),
            };
            painter.rect_filled(zone, 0.0, inks.failing_side);
        }
        for (at, side) in y_bounds {
            let edge = y(*at);
            let zone = match side {
                Side::Floor => mapper.rect.with_min_y(edge),
                Side::Ceiling => mapper.rect.with_max_y(edge),
            };
            painter.rect_filled(zone, 0.0, inks.failing_side);
        }
        for (at, _) in x_bounds {
            painter.vline(
                x(*at).round() + 0.5,
                mapper.rect.y_range(),
                Stroke::new(RULE_W, inks.limit),
            );
        }
        for (at, _) in y_bounds {
            painter.hline(
                mapper.rect.x_range(),
                y(*at).round() + 0.5,
                Stroke::new(RULE_W, inks.limit),
            );
        }
        if let Some((slope, zero)) = fit {
            let ends = [x_span.0, x_span.1].map(|at| pos2(x(at), y(zero + slope * at)));
            painter.line_segment(ends, Stroke::new(1.2, c.text_dim));
        }
        for (value_y, value_x, failing) in pairs {
            let ink = if *failing { inks.limit } else { c.text_dim };
            painter.circle_filled(pos2(x(*value_x), y(*value_y)), DOT_RADIUS, ink);
        }
    }));
    let readout = |at: f64| {
        let mut rows = vec![(x.name.to_owned(), format_value(at, x.unit))];
        if let Some((slope, zero)) = fit {
            let along = if x_log {
                at.max(f64::MIN_POSITIVE).log10()
            } else {
                at
            };
            let on = zero + slope * along;
            let on = if y_log { 10f64.powf(on) } else { on };
            rows.push((format!("{} on the fit", y.name), format_value(on, y.unit)));
        }
        rows
    };
    let _ = show(ui, &plot, ground, &readout);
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
