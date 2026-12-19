//! Lookup tables and piecewise-linear functions: their values and slopes.

use super::{Derivative, ExpressionDialect, derivative_pair};
use crate::Value;
use std::sync::Arc;

/// One-dimensional lookup data resolved and precomputed during circuit build.
#[derive(Debug, Clone, PartialEq)]
pub struct LookupTable {
    /// Sorted `(x, y)` pairs used for interpolation.
    pub points: Arc<[(Value, Value)]>,
    /// Interpolation algorithm and any build-time-precomputed coefficients.
    pub interpolation: LookupInterpolation,
    /// Whether the transient integrator should land on each `x` knot.
    pub transient_breakpoints: bool,
}

/// Interpolation algorithm for a build-time-resolved lookup table.
#[derive(Debug, Clone, PartialEq)]
pub enum LookupInterpolation {
    /// Piecewise-linear interpolation.
    Linear,
    /// Natural cubic spline, with one second derivative per knot.
    NaturalCubic { second_derivatives: Arc<[Value]> },
    /// Original Akima spline, with `(p1, p2, p3)` for each interval.
    Akima { coefficients: Arc<[[Value; 3]]> },
    /// Wodicka spline, with `(p1, p2, p3)` for each interval.
    Wodicka { coefficients: Arc<[[Value; 3]]> },
    /// First-form barycentric Lagrange interpolation weights.
    Barycentric { weights: Arc<[Value]> },
    /// ngspice's smoothed piecewise-linear law, of its pwl, pwlts or core
    /// code model; its own points, phantom ends included, replace
    /// [`LookupTable::points`] for evaluation.
    Smoothed(Arc<super::SmoothedLaw>),
}

/// Evaluate a precomputed lookup table and its derivative with respect to `x`.
///
/// Values clamp outside the knot domain. Xyce nevertheless evaluates spline
/// derivatives using the first or last interpolation interval outside that
/// domain; its linear TABLE derivative keeps its separate legacy behavior.
pub fn lookup_table_interpolate_with_derivative(
    x: Value,
    table: &LookupTable,
    expression_dialect: ExpressionDialect,
) -> (Value, Value) {
    if let LookupInterpolation::Smoothed(law) = &table.interpolation {
        return law.evaluate(x);
    }
    let points = table.points.as_ref();
    match points {
        [] => (0.0, 0.0),
        [(_, y)] => (*y, 0.0),
        _ => {
            let last = points.len() - 1;
            let below = x < points[0].0;
            let above = x > points[last].0;
            let lower = if below {
                0
            } else if above {
                last - 1
            } else {
                points
                    .partition_point(|(abscissa, _)| *abscissa <= x)
                    .saturating_sub(1)
                    .min(last - 1)
            };
            let upper = lower + 1;
            match &table.interpolation {
                LookupInterpolation::Linear => {
                    let span = points[upper].0 - points[lower].0;
                    let slope = if expression_dialect == ExpressionDialect::Xyce {
                        xyce_linear_table_derivative(x, points)
                    } else if x <= points[0].0 || x >= points[last].0 {
                        0.0
                    } else {
                        (points[upper].1 - points[lower].1) / span
                    };
                    (
                        if below {
                            points[0].1
                        } else if above {
                            points[last].1
                        } else {
                            interpolate_segment(
                                x,
                                points[lower].0,
                                points[lower].1,
                                points[upper].0,
                                points[upper].1,
                                points[lower].1,
                            )
                        },
                        slope,
                    )
                }
                LookupInterpolation::NaturalCubic { second_derivatives } => {
                    let span = points[upper].0 - points[lower].0;
                    let lower_weight = (points[upper].0 - x) / span;
                    let upper_weight = (x - points[lower].0) / span;
                    let value = if below {
                        points[0].1
                    } else if above {
                        points[last].1
                    } else {
                        lower_weight * points[lower].1
                            + upper_weight * points[upper].1
                            + ((lower_weight.powi(3) - lower_weight) * second_derivatives[lower]
                                + (upper_weight.powi(3) - upper_weight) * second_derivatives[upper])
                                * span.powi(2)
                                / 6.0
                    };
                    let derivative = if expression_dialect != ExpressionDialect::Xyce
                        && (x <= points[0].0 || x >= points[last].0)
                    {
                        0.0
                    } else {
                        (points[upper].1 - points[lower].1) / span
                            + span
                                * (-(3.0 * lower_weight.powi(2) - 1.0) * second_derivatives[lower]
                                    + (3.0 * upper_weight.powi(2) - 1.0)
                                        * second_derivatives[upper])
                                / 6.0
                    };
                    (value, derivative)
                }
                LookupInterpolation::Akima { coefficients }
                | LookupInterpolation::Wodicka { coefficients } => {
                    let offset = x - points[lower].0;
                    let [p1, p2, p3] = coefficients[lower];
                    let value = if below {
                        points[0].1
                    } else if above {
                        points[last].1
                    } else {
                        points[lower].1 + offset * (p1 + offset * (p2 + p3 * offset))
                    };
                    let derivative = if expression_dialect != ExpressionDialect::Xyce
                        && (x <= points[0].0 || x >= points[last].0)
                    {
                        0.0
                    } else {
                        p1 + offset * (2.0 * p2 + 3.0 * p3 * offset)
                    };
                    (value, derivative)
                }
                LookupInterpolation::Barycentric { weights } => {
                    let value = if below {
                        points[0].1
                    } else if above {
                        points[last].1
                    } else {
                        barycentric_first_form_value(x, points, weights)
                    };
                    let derivative = if expression_dialect != ExpressionDialect::Xyce
                        && (x <= points[0].0 || x >= points[last].0)
                    {
                        0.0
                    } else if expression_dialect == ExpressionDialect::Xyce {
                        barycentric_first_form_derivative(x, points, weights)
                    } else if let Some(knot_index) = points.iter().position(|(knot, _)| x == *knot)
                    {
                        barycentric_knot_derivative(knot_index, points, weights)
                    } else {
                        barycentric_first_form_derivative(x, points, weights)
                    };
                    (value, derivative)
                }
                // Taken above, before the knots are searched.
                LookupInterpolation::Smoothed(law) => law.evaluate(x),
            }
        }
    }
}

fn xyce_linear_table_derivative(x: Value, points: &[(Value, Value)]) -> Value {
    match points {
        [] | [_] => 0.0,
        [left, right] => {
            // Preserve Xyce 7.10's two-point compatibility condition, which
            // compares the input against ordinate rather than abscissa bounds.
            if x >= left.1 && x <= right.1 {
                (right.1 - left.1) / (right.0 - left.0)
            } else {
                0.0
            }
        }
        _ => {
            let first_x = points[0].0;
            let last_x = points[points.len() - 1].0;
            if x <= first_x || x >= last_x {
                return 0.0;
            }

            // The slope blends from one segment's slope to the next between
            // segment midpoints. Lookup tables are sorted with distinct
            // abscissas, so the midpoints never decrease and the first one at
            // or above `x` is found by bisection instead of a scan: a
            // 100k-row `tablefile` is evaluated at every Newton iteration.
            // `x <= midpoint` failing for a NaN input keeps NaN on the
            // past-the-last-midpoint branch, as a scan would.
            let midpoint = |segment: usize| 0.5 * (points[segment].0 + points[segment + 1].0);
            let slope = |segment: usize| {
                (points[segment + 1].1 - points[segment].1)
                    / (points[segment + 1].0 - points[segment].0)
            };
            let segments = points.len() - 1;
            let (mut low, mut high) = (0, segments);
            while low < high {
                let middle = low + (high - low) / 2;
                if x <= midpoint(middle) {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            let (previous_x, previous_slope) = if low == 0 {
                (first_x, 0.0)
            } else {
                (midpoint(low - 1), slope(low - 1))
            };
            if low == segments {
                interpolate_segment(x, previous_x, previous_slope, last_x, 0.0, previous_slope)
            } else {
                interpolate_segment(
                    x,
                    previous_x,
                    previous_slope,
                    midpoint(low),
                    slope(low),
                    previous_slope,
                )
            }
        }
    }
}

fn barycentric_first_form_value(x: Value, points: &[(Value, Value)], weights: &[Value]) -> Value {
    let mut product = 1.0;
    for &(knot, value) in points {
        let offset = x - knot;
        product *= offset;
        if offset == 0.0 {
            return value;
        }
    }

    let mut sum = 0.0;
    for (index, &(knot, value)) in points.iter().enumerate() {
        sum += (weights[index] / (x - knot)) * value;
    }
    sum * product
}

fn barycentric_first_form_derivative(
    x: Value,
    points: &[(Value, Value)],
    weights: &[Value],
) -> Value {
    let mut product = 1.0;
    for &(knot, _) in points {
        product *= x - knot;
    }

    let mut product_derivative = 0.0;
    for &(knot, _) in points {
        product_derivative += product / (x - knot);
    }

    let mut sum = 0.0;
    let mut sum_derivative = 0.0;
    for (index, &(knot, value)) in points.iter().enumerate() {
        let offset = x - knot;
        sum += (weights[index] / offset) * value;
        sum_derivative -= (weights[index] / (offset * offset)) * value;
    }
    product_derivative * sum + product * sum_derivative
}

fn barycentric_knot_derivative(
    knot_index: usize,
    points: &[(Value, Value)],
    weights: &[Value],
) -> Value {
    let (knot, value) = points[knot_index];
    points
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != knot_index)
        .map(|(index, &(other_knot, other_value))| {
            weights[index] * (other_value - value) / (weights[knot_index] * (knot - other_knot))
        })
        .sum()
}

/// `table(x, x1, y1, …)` at `x`: linear between knots, flat outside them.
/// `args` holds the knot pairs, `x` excluded.
#[doc(hidden)]
pub fn table_interpolate_from_args(x: Value, args: &[Value]) -> Value {
    let pair_count = args.len() / 2;
    if pair_count == 0 {
        return 0.0;
    }

    let first_x = args[0];
    let first_y = args[1];
    if pair_count == 1 {
        return first_y;
    }

    if x <= first_x {
        return first_y;
    }

    let last_idx = 2 * (pair_count - 1);
    let last_x = args[last_idx];
    let last_y = args[last_idx + 1];
    if x >= last_x {
        return last_y;
    }

    for i in 0..(pair_count - 1) {
        let idx = 2 * i;
        let x1 = args[idx];
        let y1 = args[idx + 1];
        let x2 = args[idx + 2];
        let y2 = args[idx + 3];
        if x >= x1 && x <= x2 {
            return interpolate_segment(x, x1, y1, x2, y2, y1);
        }
    }

    last_y
}

/// `pwl(x, x1, y1, …)` at `x`: linear between knots and extrapolated
/// along the end segments. `args` holds the knot pairs, `x` excluded.
#[doc(hidden)]
pub fn pwl_interpolate_from_args(x: Value, args: &[Value]) -> Value {
    let pair_count = args.len() / 2;
    if pair_count == 0 {
        return 0.0;
    }

    let first_x = args[0];
    let first_y = args[1];
    if pair_count == 1 {
        return first_y;
    }

    let second_x = args[2];
    let second_y = args[3];
    let last_idx = 2 * (pair_count - 1);
    let prev_idx = last_idx - 2;
    let last_x = args[last_idx];
    let last_y = args[last_idx + 1];
    let prev_x = args[prev_idx];
    let prev_y = args[prev_idx + 1];
    let ascending = last_x >= first_x;

    if ascending {
        if x <= first_x {
            return interpolate_segment(x, first_x, first_y, second_x, second_y, first_y);
        }
        if x >= last_x {
            return interpolate_segment(x, prev_x, prev_y, last_x, last_y, last_y);
        }
    } else {
        if x >= first_x {
            return interpolate_segment(x, first_x, first_y, second_x, second_y, first_y);
        }
        if x <= last_x {
            return interpolate_segment(x, prev_x, prev_y, last_x, last_y, last_y);
        }
    }

    for i in 0..(pair_count - 1) {
        let idx = 2 * i;
        let x1 = args[idx];
        let y1 = args[idx + 1];
        let x2 = args[idx + 2];
        let y2 = args[idx + 3];
        let in_segment = if ascending {
            x >= x1 && x <= x2
        } else {
            x <= x1 && x >= x2
        };
        if in_segment {
            return interpolate_segment(x, x1, y1, x2, y2, y1);
        }
    }

    last_y
}

#[inline]
fn interpolate_segment(x: Value, x1: Value, y1: Value, x2: Value, y2: Value, flat: Value) -> Value {
    let dx = x2 - x1;
    if !dx.is_finite() || dx == 0.0 {
        return flat;
    }
    let t = (x - x1) / dx;
    y1 + t * (y2 - y1)
}

/// The derivative evaluator's `table()`: its value and slope at `x`, the
/// slope carried along `dx`.
#[doc(hidden)]
pub fn table_points_with_derivative(
    x: Value,
    dx: Derivative,
    points: &[(Value, Value)],
) -> Option<(Value, Derivative)> {
    if points.is_empty() {
        return derivative_pair(0.0, 0.0);
    }
    if points.len() == 1 {
        return derivative_pair(points[0].1, 0.0);
    }
    if x <= points[0].0 {
        return derivative_pair(points[0].1, 0.0);
    }
    let last = points.len() - 1;
    if x >= points[last].0 {
        return derivative_pair(points[last].1, 0.0);
    }
    let mut segment = (points[0], points[1]);
    if x > points[0].0 {
        for pair in points.windows(2) {
            let left = pair[0];
            let right = pair[1];
            segment = (left, right);
            if x <= right.0 {
                break;
            }
        }
    }
    linear_segment_with_derivative(x, dx, segment)
}

/// The derivative evaluator's `pwl()`: its value and slope at `x`, the
/// slope carried along `dx`.
#[doc(hidden)]
pub fn pwl_points_with_derivative(
    x: Value,
    dx: Derivative,
    points: &[(Value, Value)],
) -> Option<(Value, Derivative)> {
    if points.is_empty() {
        return derivative_pair(0.0, 0.0);
    }
    if points.len() == 1 {
        return derivative_pair(points[0].1, 0.0);
    }

    let last = points.len() - 1;
    let ascending = points[last].0 >= points[0].0;
    let segment = if ascending {
        if x <= points[0].0 {
            (points[0], points[1])
        } else if x >= points[last].0 {
            (points[last - 1], points[last])
        } else {
            points
                .windows(2)
                .find(|pair| x >= pair[0].0 && x <= pair[1].0)
                .map(|pair| (pair[0], pair[1]))
                .unwrap_or((points[last - 1], points[last]))
        }
    } else if x >= points[0].0 {
        (points[0], points[1])
    } else if x <= points[last].0 {
        (points[last - 1], points[last])
    } else {
        points
            .windows(2)
            .find(|pair| x <= pair[0].0 && x >= pair[1].0)
            .map(|pair| (pair[0], pair[1]))
            .unwrap_or((points[last - 1], points[last]))
    };

    linear_segment_with_derivative(x, dx, segment)
}

fn linear_segment_with_derivative(
    x: Value,
    dx: Derivative,
    ((x0, y0), (x1, y1)): ((Value, Value), (Value, Value)),
) -> Option<(Value, Derivative)> {
    let span = x1 - x0;
    if !span.is_finite() || span == 0.0 {
        return derivative_pair(y0, 0.0);
    }
    let slope = (y1 - y0) / span;
    derivative_pair(y0 + (x - x0) * slope, slope * dx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The segment-by-segment walk the bisection replaced, kept as the oracle.
    fn xyce_linear_table_derivative_by_scan(x: Value, points: &[(Value, Value)]) -> Value {
        let first_x = points[0].0;
        let last_x = points[points.len() - 1].0;
        if x <= first_x || x >= last_x {
            return 0.0;
        }
        let mut previous_x = first_x;
        let mut previous_slope = 0.0;
        for pair in points.windows(2) {
            let midpoint = 0.5 * (pair[0].0 + pair[1].0);
            let slope = (pair[1].1 - pair[0].1) / (pair[1].0 - pair[0].0);
            if x <= midpoint {
                return interpolate_segment(
                    x,
                    previous_x,
                    previous_slope,
                    midpoint,
                    slope,
                    previous_slope,
                );
            }
            previous_x = midpoint;
            previous_slope = slope;
        }
        interpolate_segment(x, previous_x, previous_slope, last_x, 0.0, previous_slope)
    }

    #[test]
    fn xyce_linear_table_derivative_bisects_to_the_scan_bits() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as Value / (1u64 << 53) as Value
        };
        for count in [3usize, 4, 5, 17, 256, 1_001] {
            let mut x = -1.0e-3;
            let points = (0..count)
                .map(|_| {
                    x += 1.0e-9 + next() * 1.0e-6;
                    (x, next() * 2.0 - 1.0)
                })
                .collect::<Vec<_>>();
            let mut probes = vec![
                Value::NAN,
                Value::NEG_INFINITY,
                Value::INFINITY,
                points[0].0 - 1.0,
                points[count - 1].0 + 1.0,
            ];
            for (index, pair) in points.windows(2).enumerate() {
                let midpoint = 0.5 * (pair[0].0 + pair[1].0);
                probes.extend([
                    pair[0].0,
                    pair[0].0.next_up(),
                    midpoint.next_down(),
                    midpoint,
                    midpoint.next_up(),
                    pair[1].0.next_down(),
                    pair[0].0 + next() * (pair[1].0 - pair[0].0),
                ]);
                if index == count - 2 {
                    probes.push(pair[1].0);
                }
            }
            for probe in probes {
                let bisected = xyce_linear_table_derivative(probe, &points);
                let scanned = xyce_linear_table_derivative_by_scan(probe, &points);
                assert!(
                    bisected.to_bits() == scanned.to_bits()
                        || (bisected.is_nan() && scanned.is_nan()),
                    "{count}-point table at x={probe:e}: bisection {bisected:e} != scan {scanned:e}"
                );
            }
        }
    }
}
