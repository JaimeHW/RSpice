//! Datasheet points laid over a curve, and how far the curve lies from them.

use serde::{Deserialize, Serialize};

use super::{CurveData, Fixture};

/// Points read off a datasheet's plot, laid over the curve that plots the
/// same quantities: the fixture's pane, the family member and the
/// temperature the datasheet drew them at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasheetPoints {
    pub fixture: Fixture,
    pub pane: usize,
    /// The quantity, where the pane plots several.
    pub series: Option<String>,
    /// The family value the datasheet's curve was drawn at.
    pub step: Option<f64>,
    /// The temperature, in °C.
    pub temperature: Option<f64>,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

/// How far `curve` lies from datasheet points `x`, `y`: the root mean square
/// of the curve's difference from each point it spans, relative to the
/// point, in percent. A point on a decade axis is matched along the decade;
/// a point at zero, or beyond either end of the curve, is not counted.
/// `None` where the curve spans none of the points.
#[must_use]
pub fn fit_error_percent(curve: &CurveData, x: &[f64], y: &[f64], log_x: bool) -> Option<f64> {
    let along = |value: f64| if log_x { value.log10() } else { value };
    let mut squares = 0.0;
    let mut counted = 0_usize;
    for (&point_x, &point_y) in x.iter().zip(y) {
        if point_y == 0.0 || !point_x.is_finite() || !point_y.is_finite() {
            continue;
        }
        if log_x && point_x <= 0.0 {
            continue;
        }
        let Some(model) = interpolate(curve, along(point_x), &along) else {
            continue;
        };
        let relative = (model - point_y) / point_y.abs();
        squares += relative * relative;
        counted += 1;
    }
    (counted > 0).then(|| (squares / counted as f64).sqrt() * 100.0)
}

/// The curve's value at `at`, along the first of its segments that spans it.
fn interpolate(curve: &CurveData, at: f64, along: &dyn Fn(f64) -> f64) -> Option<f64> {
    curve
        .x
        .windows(2)
        .zip(curve.y.windows(2))
        .find_map(|(xs, ys)| {
            let (left, right) = (along(xs[0]), along(xs[1]));
            if !left.is_finite() || !right.is_finite() {
                return None;
            }
            let (low, high) = if left <= right {
                (left, right)
            } else {
                (right, left)
            };
            if at < low || at > high {
                return None;
            }
            if right == left {
                return Some(ys[0]);
            }
            let fraction = (at - left) / (right - left);
            Some(ys[0] + (ys[1] - ys[0]) * fraction)
        })
}
