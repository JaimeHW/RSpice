//! A specification's trials binned for a picture: the small histogram a
//! Monte Carlo row carries in its Distribution cell, and the model the
//! inspector's plots read.
//!
//! A quantity whose values span decades is binned on the logarithm of its
//! values, so its bars and its normal fit are the logarithm's; its limits
//! stand on the same axis.

use egui::{Color32, Painter, Rect, Stroke, pos2};

use super::super::histogram::{
    Bound, HistogramModel, Side, histogram_model, histogram_model_binned,
};
use crate::ui::tokens::Tokens;

/// One specification's trials, binned on the axis they are drawn on.
#[derive(Debug, Clone, PartialEq)]
pub(in super::super) struct Distribution {
    /// The bins, in the axis's space: the logarithm for a log axis.
    pub(in super::super) bins: HistogramModel,
    /// The same trials in bins half as wide, for the small picture a row
    /// carries: forty trials there read as a shape, not a few blocks.
    pub(in super::super) fine: HistogramModel,
    /// The axis is the base-ten logarithm of the values.
    pub(in super::super) log: bool,
}

impl Distribution {
    /// The value a point of the axis stands for.
    pub(in super::super) fn value(&self, at: f64) -> f64 {
        if self.log { 10f64.powf(at) } else { at }
    }

    /// The point of the axis a value stands at; `None` for a value a log
    /// axis has no place for.
    pub(in super::super) fn at(&self, value: f64) -> Option<f64> {
        if !self.log {
            return value.is_finite().then_some(value);
        }
        (value.is_finite() && value > 0.0).then(|| value.log10())
    }

    /// The normal fit's height over `at`, in trials per bin.
    pub(in super::super) fn fit(&self, at: f64) -> f64 {
        fit_over(&self.bins, at)
    }
}

/// The normal fit of `bins`'s trials over `at`, in trials per bin.
fn fit_over(bins: &HistogramModel, at: f64) -> f64 {
    let total = bins.counts.iter().sum::<usize>() as f64;
    let width = bins
        .edges
        .get(1)
        .zip(bins.edges.first())
        .map_or(0.0, |(b, a)| b - a);
    if bins.std_dev <= 0.0 || width <= 0.0 {
        return 0.0;
    }
    let z = (at - bins.mean) / bins.std_dev;
    total * width * (-0.5 * z * z).exp() / (bins.std_dev * (2.0 * std::f64::consts::PI).sqrt())
}

/// Bin `samples`, each a value and whether its trial passed, against
/// `limits`, on a log axis when `log`.
pub(in super::super) fn distribution(
    samples: &[(f64, bool)],
    limits: &[Bound],
    log: bool,
) -> Option<Distribution> {
    let place = |value: f64| {
        if log {
            (value.is_finite() && value > 0.0).then(|| value.log10())
        } else {
            Some(value)
        }
    };
    let samples = samples
        .iter()
        .filter_map(|(value, passing)| Some((place(*value)?, *passing)))
        .collect::<Vec<_>>();
    let limits = limits
        .iter()
        .filter_map(|bound| {
            Some(Bound {
                value: place(bound.value)?,
                side: bound.side,
            })
        })
        .collect::<Vec<_>>();
    Some(Distribution {
        bins: histogram_model(&samples, &limits)?,
        fine: histogram_model_binned(&samples, &limits, 3.0)?,
        log,
    })
}

/// The bounds a limit draws, each with the side that fails.
pub(in super::super) fn bounds_of(
    comparison: &rspice_results::specification::SpecificationComparison,
) -> Vec<Bound> {
    let (floor, ceiling) = comparison.bounds();
    floor
        .map(|value| Bound {
            value,
            side: Side::Floor,
        })
        .into_iter()
        .chain(ceiling.map(|value| Bound {
            value,
            side: Side::Ceiling,
        }))
        .collect()
}

/// The inks a distribution picture is drawn in: bars in the neutral grey,
/// the failing trials' part of a bar and the failing side of a limit in
/// washes of the failing tone, the limits in it, the normal fit in the
/// secondary text.
#[derive(Debug, Clone, Copy)]
pub(in super::super) struct Inks {
    pub(in super::super) bar: Color32,
    pub(in super::super) failing_bar: Color32,
    pub(in super::super) failing_side: Color32,
    pub(in super::super) limit: Color32,
    pub(in super::super) fit: Color32,
    pub(in super::super) axis: Color32,
    pub(in super::super) faint: Color32,
    /// The chosen trial's tick: the selection's amber.
    pub(in super::super) mark: Color32,
}

impl Inks {
    pub(in super::super) fn of(t: &Tokens) -> Self {
        let c = t.color;
        Self {
            bar: c.border_strong,
            failing_bar: c.err.gamma_multiply(0.45),
            failing_side: c.err.gamma_multiply(0.09),
            limit: c.err,
            fit: c.text_dim,
            axis: c.border_strong,
            faint: c.text_faint,
            mark: c.accent,
        }
    }
}

/// Paint `model` small across `room`: the failing side of each limit
/// washed, the bars from the foot, the failing part of each in the failing
/// wash, the normal fit over them, the limits and the foot rule; `log` in
/// the corner when the axis is the logarithm's; and the chosen trial's
/// value `mark` as a thin tick in the selection's amber.
pub(in super::super) fn paint_spark(
    painter: &Painter,
    room: Rect,
    model: &Distribution,
    (inks, mark): (Inks, Option<f64>),
) {
    let bins = &model.fine;
    let (low, high) = bins.axis;
    if high.partial_cmp(&low) != Some(std::cmp::Ordering::Greater)
        || room.width() < 4.0
        || room.height() < 4.0
    {
        return;
    }
    let x = |at: f64| room.left() + ((at - low) / (high - low)) as f32 * room.width();
    let peak = bins.counts.iter().copied().max().unwrap_or(0).max(1) as f64;
    let top = peak.max(
        (0..=24)
            .map(|step| {
                let at = low + (high - low) * f64::from(step) / 24.0;
                fit_over(bins, at)
            })
            .fold(0.0, f64::max),
    ) * 1.08;
    let y = |count: f64| room.bottom() - (count / top) as f32 * room.height();
    for bound in &bins.limits {
        let at = x(bound.value.clamp(low, high));
        let side = match bound.side {
            Side::Floor => room.with_max_x(at),
            Side::Ceiling => room.with_min_x(at),
        };
        painter.rect_filled(side, 0.0, inks.failing_side);
    }
    for ((edge, &count), &failing) in bins.edges.windows(2).zip(&bins.counts).zip(&bins.failing) {
        if count == 0 {
            continue;
        }
        let left = x(edge[0]).round() + 0.5;
        let right = (x(edge[1]).round() - 0.5).max(left + 1.0);
        if count > failing {
            painter.rect_filled(
                Rect::from_min_max(pos2(left, y(count as f64)), pos2(right, y(failing as f64))),
                0.0,
                inks.bar,
            );
        }
        if failing > 0 {
            painter.rect_filled(
                Rect::from_min_max(pos2(left, y(failing as f64)), pos2(right, room.bottom())),
                0.0,
                inks.failing_bar,
            );
        }
    }
    if bins.std_dev > 0.0 {
        let steps = (room.width() / 2.0).max(8.0) as usize;
        let curve = (0..=steps)
            .map(|step| {
                let at = low + (high - low) * step as f64 / steps as f64;
                pos2(x(at), y(fit_over(bins, at)).max(room.top()))
            })
            .collect::<Vec<_>>();
        painter.add(egui::Shape::line(curve, Stroke::new(1.0, inks.fit)));
    }
    for bound in &bins.limits {
        let at = x(bound.value.clamp(low, high)).round() + 0.5;
        painter.vline(at, room.y_range(), Stroke::new(1.0, inks.limit));
    }
    painter.hline(
        room.x_range(),
        room.bottom() - 0.5,
        Stroke::new(1.0, inks.axis),
    );
    if let Some(at) = mark.and_then(|value| model.at(value)) {
        let at = x(at.clamp(low, high)).round() + 0.5;
        painter.vline(at, room.y_range(), Stroke::new(1.0, inks.mark));
    }
    if model.log {
        painter.text(
            pos2(room.left() + 2.0, room.top()),
            egui::Align2::LEFT_TOP,
            "log",
            crate::ui::theme::sans(
                crate::ui::tokens::FS_0 - 2.0,
                crate::ui::theme::FontWeight::Regular,
            ),
            inks.faint,
        );
    }
}
