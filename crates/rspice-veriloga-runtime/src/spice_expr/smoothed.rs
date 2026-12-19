//! Smoothed piecewise-linear laws: straight segments joined at each interior
//! point by the parabola tangent to both, as ngspice's pwl, pwlts and core
//! code models evaluate them (`cm_smooth_corner`).
//!
//! The corner is evaluated about its own breakpoint, `y0 + sl·dx + k·u²`
//! with `dx = x − x0` and `u = dx + d`, rather than as a polynomial in the
//! absolute input. Away from zero that form keeps each term within an
//! ulp or two of exact, where the absolute polynomial cancels.

use super::lookup::{LookupInterpolation, LookupTable};
use crate::Value;
use std::sync::Arc;

/// A smoothed law, resolved when the circuit is built: everything but the
/// input is a constant.
#[derive(Debug, Clone, PartialEq)]
pub struct SmoothedLaw {
    /// The points the law runs through, phantom ends included for pwl.
    points: Box<[(Value, Value)]>,
    /// `midpoints[i]` is halfway from point `i` to point `i + 1`: the
    /// boundary between their regions.
    midpoints: Box<[Value]>,
    /// The slope of the segment from point `i` to point `i + 1`.
    slopes: Box<[Value]>,
    /// For each interior point `i`, at `i − 1`: the corner's half-width `d`
    /// and curvature `k = (su − sl) / (4d)`.
    corners: Box<[(Value, Value)]>,
    /// For pwl, the abscissae a transient run lands on when the law reads
    /// time: each corner's edges and its point, where the lower edge is past
    /// zero. Empty for core.
    breakpoints: Box<[Value]>,
}

impl SmoothedLaw {
    /// Lay the law out over `points`, whose interior points get corners of
    /// half-width `input_domain`, as a fraction of the shorter neighbouring
    /// segment when `fraction` is set.
    fn new(points: Vec<(Value, Value)>, input_domain: Value, fraction: bool) -> Self {
        let segments = points.windows(2);
        let midpoints = segments
            .clone()
            .map(|pair| (pair[0].0 + pair[1].0) / 2.0)
            .collect::<Box<[_]>>();
        let slopes = segments
            .map(|pair| (pair[1].1 - pair[0].1) / (pair[1].0 - pair[0].0))
            .collect::<Box<[_]>>();
        let corners = (1..points.len() - 1)
            .map(|index| {
                let below = points[index].0 - points[index - 1].0;
                let above = points[index + 1].0 - points[index].0;
                let half_width = if fraction {
                    input_domain * below.min(above)
                } else {
                    input_domain
                };
                let curvature = (slopes[index] - slopes[index - 1]) / (4.0 * half_width);
                (half_width, curvature)
            })
            .collect();
        Self {
            points: points.into_boxed_slice(),
            midpoints,
            slopes,
            corners,
            breakpoints: Box::new([]),
        }
    }

    /// The law's value and slope at `x`; NaN for both where `x` is not
    /// finite.
    pub fn evaluate(&self, x: Value) -> (Value, Value) {
        if !x.is_finite() {
            return (Value::NAN, Value::NAN);
        }
        let last = self.points.len() - 1;
        if x <= self.midpoints[0] {
            let (x0, y0) = self.points[0];
            let slope = self.slopes[0];
            return (y0 + (x - x0) * slope, slope);
        }
        if x >= self.midpoints[last - 1] {
            let (x0, y0) = self.points[last];
            let slope = self.slopes[last - 1];
            return (y0 + (x - x0) * slope, slope);
        }
        // The interior point whose region, from the midpoint below it up to
        // the one above, holds `x`: the upper region at a midpoint.
        let index = self.midpoints.partition_point(|midpoint| *midpoint <= x);
        let (x0, y0) = self.points[index];
        let (half_width, curvature) = self.corners[index - 1];
        let (below, above) = (self.slopes[index - 1], self.slopes[index]);
        let dx = x - x0;
        if x < x0 - half_width {
            (y0 + dx * below, below)
        } else if x < x0 + half_width {
            let u = dx + half_width;
            (
                y0 + below * dx + curvature * u * u,
                below + 2.0 * curvature * u,
            )
        } else {
            (y0 + dx * above, above)
        }
    }

    /// The abscissae a transient run lands on when a pwl law reads time.
    pub fn breakpoints(&self) -> &[Value] {
        &self.breakpoints
    }
}

/// Check that `points` are finite and strictly increasing in x, naming the
/// arrays as `x_name` and `y_name` where they are not.
fn check_points(points: &[(Value, Value)], x_name: &str, y_name: &str) -> Result<(), String> {
    if points.len() < 2 {
        return Err(format!(
            "{x_name} and {y_name} need at least two points; there are {}",
            points.len()
        ));
    }
    for (index, &(x, y)) in points.iter().enumerate() {
        if !x.is_finite() {
            return Err(format!("{x_name}[{index}] is not a finite number"));
        }
        if !y.is_finite() {
            return Err(format!("{y_name}[{index}] is not a finite number"));
        }
        if index > 0 && x <= points[index - 1].0 {
            return Err(format!(
                "{x_name} must be strictly increasing; point {index} has {x_name}={x}"
            ));
        }
    }
    Ok(())
}

fn check_domain(input_domain: Value) -> Result<(), String> {
    if input_domain.is_finite() && input_domain > 0.0 {
        Ok(())
    } else {
        Err(format!(
            "input_domain must be a positive finite number; it is {input_domain}"
        ))
    }
}

/// A pwl law and whether its corners break ngspice's 50% rule.
#[derive(Debug, Clone, PartialEq)]
pub struct SmoothedPwl {
    pub table: LookupTable,
    /// With an absolute `input_domain`, a segment is shorter than two
    /// corner half-widths, so neighbouring corners overlap and the law
    /// jumps at the midpoint between them. ngspice runs such a table and
    /// warns "Violation of 50% rule in breakpoints".
    pub breaks_half_rule: bool,
}

impl LookupTable {
    /// ngspice's pwl law over `points`, for the pwl code model with its
    /// input and for pwlts with time. The table runs on past each end
    /// through a phantom point as far again as its neighbour, level with the
    /// end point when `limit` is set; past the midpoint to the phantom it is
    /// that last segment's line.
    pub fn smoothed_pwl(
        points: &[(Value, Value)],
        input_domain: Value,
        fraction: bool,
        limit: bool,
    ) -> Result<SmoothedPwl, String> {
        check_points(points, "x_array", "y_array")?;
        check_domain(input_domain)?;
        let (first, second) = (points[0], points[1]);
        let (last, before_last) = (points[points.len() - 1], points[points.len() - 2]);
        let mut extended = Vec::with_capacity(points.len() + 2);
        extended.push((
            2.0 * first.0 - second.0,
            if limit {
                first.1
            } else {
                2.0 * first.1 - second.1
            },
        ));
        extended.extend_from_slice(points);
        extended.push((
            2.0 * last.0 - before_last.0,
            if limit {
                last.1
            } else {
                2.0 * last.1 - before_last.1
            },
        ));
        let mut law = SmoothedLaw::new(extended, input_domain, fraction);
        law.breakpoints = law
            .corners
            .iter()
            .zip(points)
            .filter(|&(&(half_width, _), &(x, _))| x - half_width > 0.0)
            .flat_map(|(&(half_width, _), &(x, _))| [x - half_width, x, x + half_width])
            .collect();
        // ngspice's own test, with its allowance for rounding.
        let breaks_half_rule = !fraction
            && points
                .windows(2)
                .any(|pair| pair[1].0 - pair[0].0 < 0.999999999 * (2.0 * input_domain));
        Ok(SmoothedPwl {
            table: Self {
                points: points.into(),
                interpolation: LookupInterpolation::Smoothed(Arc::new(law)),
                transient_breakpoints: true,
            },
            breaks_half_rule,
        })
    }

    /// ngspice's core law in pwl mode over `points` of (H, B): corners at the
    /// interior points only, and the first and last segments' lines beyond
    /// the midpoints next to the ends. A table whose corners would overlap,
    /// with an absolute `input_domain`, is refused: the code model has no
    /// answer for it.
    pub fn smoothed_core(
        points: &[(Value, Value)],
        input_domain: Value,
        fraction: bool,
    ) -> Result<Self, String> {
        check_points(points, "h_array", "b_array")?;
        check_domain(input_domain)?;
        if !fraction
            && let Some(pair) = points
                .windows(2)
                .find(|pair| pair[1].0 - pair[0].0 < 2.0 * input_domain)
        {
            return Err(format!(
                "input_domain={input_domain} is more than half of the h_array segment from {} to {}; use fraction=true or a smaller input_domain",
                pair[0].0, pair[1].0
            ));
        }
        Ok(Self {
            points: points.into(),
            interpolation: LookupInterpolation::Smoothed(Arc::new(SmoothedLaw::new(
                points.to_vec(),
                input_domain,
                fraction,
            ))),
            transient_breakpoints: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ExpressionDialect, lookup_table_interpolate_with_derivative};
    use super::*;

    const EPS: Value = Value::EPSILON;

    /// Half an ulp of `x`: how far a decimal input or a rounded reference
    /// can sit from the exact number it stands for.
    fn half_ulp(x: Value) -> Value {
        let x = x.abs();
        if x == 0.0 {
            return 0.0;
        }
        (Value::from_bits(x.to_bits() + 1) - x) / 2.0
    }

    fn law(table: &LookupTable) -> &SmoothedLaw {
        match &table.interpolation {
            LookupInterpolation::Smoothed(law) => law,
            other => panic!("not a smoothed law: {other:?}"),
        }
    }

    /// The evaluation bound at `x`: the magnitudes of the terms the value
    /// and the slope are summed from, `|y0| + |sl·dx| + |k·u²|` and
    /// `|sl| + |2ku|`, each times two machine epsilons.
    fn bound(law: &SmoothedLaw, x: Value) -> (Value, Value) {
        let last = law.points.len() - 1;
        let line = |(x0, y0): (Value, Value), slope: Value| {
            (
                2.0 * EPS * (y0.abs() + (slope * (x - x0)).abs()),
                2.0 * EPS * slope.abs(),
            )
        };
        if x <= law.midpoints[0] {
            return line(law.points[0], law.slopes[0]);
        }
        if x >= law.midpoints[last - 1] {
            return line(law.points[last], law.slopes[last - 1]);
        }
        let index = law.midpoints.partition_point(|midpoint| *midpoint <= x);
        let (x0, y0) = law.points[index];
        let (d, k) = law.corners[index - 1];
        let (below, above) = (law.slopes[index - 1], law.slopes[index]);
        if x < x0 - d {
            line((x0, y0), below)
        } else if x < x0 + d {
            let u = x - x0 + d;
            (
                2.0 * EPS * (y0.abs() + (below * (x - x0)).abs() + (k * u * u).abs()),
                2.0 * EPS * (below.abs() + (2.0 * k * u).abs()),
            )
        } else {
            line((x0, y0), above)
        }
    }

    /// One reference row: x and the exact value and slope there, each as a
    /// numerator over a denominator.
    type Row = ((i64, i64), (i64, i64), (i64, i64));

    /// Check `table` at each row's x, rounded to the nearest double, against
    /// the exact value and slope. The tolerance is the evaluation bound, plus
    /// what rounding the reference and the input moves the exact answer:
    /// half an ulp of each reference, and the slope (for the value) or the
    /// curvature (for the slope) times the input's rounding.
    fn check(name: &str, table: &LookupTable, rows: &[Row]) {
        let ratio = |(n, d): (i64, i64)| n as Value / d as Value;
        for &(x, y, slope) in rows {
            let x = ratio(x);
            check_point(name, law(table), x, half_ulp(x), ratio(y), ratio(slope));
        }
    }

    /// Check the law at `x`, at most `offset` from the exact input whose
    /// exact value and slope are `y` and `slope`.
    fn check_point(name: &str, law: &SmoothedLaw, x: Value, offset: Value, y: Value, slope: Value) {
        let (value, derivative) = law.evaluate(x);
        let (value_bound, slope_bound) = bound(law, x);
        // The largest second derivative anywhere: 2k on a corner, 0 on a
        // line.
        let curvature = law
            .corners
            .iter()
            .map(|&(_, k)| (2.0 * k).abs())
            .fold(0.0, Value::max);
        let value_tolerance =
            value_bound + half_ulp(y) + (slope.abs() + curvature * offset) * offset;
        let slope_tolerance = slope_bound + half_ulp(slope) + curvature * offset;
        assert!(
            (value - y).abs() <= value_tolerance,
            "{name} at {x}: value {value:e}, exact {y:e}, tolerance {value_tolerance:e}"
        );
        assert!(
            (derivative - slope).abs() <= slope_tolerance,
            "{name} at {x}: slope {derivative:e}, exact {slope:e}, tolerance {slope_tolerance:e}"
        );
    }

    const PWL_POINTS: [(Value, Value); 4] = [(0.0, 0.0), (1.0, 1.0), (2.0, 1.5), (4.0, 0.5)];

    #[test]
    fn pwl_law_matches_the_exact_reference_values() {
        let x = [
            (-3, 1),
            (-1, 2),
            (-1, 10),
            (-1, 20),
            (0, 1),
            (1, 20),
            (1, 10),
            (1, 2),
            (9, 10),
            (19, 20),
            (1, 1),
            (21, 20),
            (11, 10),
            (19, 10),
            (39, 20),
            (2, 1),
            (41, 20),
            (21, 10),
            (3, 1),
            (39, 10),
            (4, 1),
            (41, 10),
            (21, 5),
            (5, 1),
            (7, 1),
        ];
        // y and dy/dx for each of the three tables below, row by row.
        let expected: [[(i64, i64); 6]; 25] = [
            [(-3, 1), (1, 1), (0, 1), (0, 1), (0, 1), (0, 1)],
            [(-1, 2), (1, 1), (0, 1), (0, 1), (0, 1), (0, 1)],
            [(-1, 10), (1, 1), (0, 1), (0, 1), (1, 80), (1, 4)],
            [(-1, 20), (1, 1), (1, 160), (1, 4), (9, 320), (3, 8)],
            [(0, 1), (1, 1), (1, 40), (1, 2), (1, 20), (1, 2)],
            [(1, 20), (1, 1), (9, 160), (3, 4), (5, 64), (5, 8)],
            [(1, 10), (1, 1), (1, 10), (1, 1), (9, 80), (3, 4)],
            [(1, 2), (1, 1), (1, 2), (1, 1), (1, 2), (1, 1)],
            [(9, 10), (1, 1), (9, 10), (1, 1), (143, 160), (7, 8)],
            [(303, 320), (7, 8), (303, 320), (7, 8), (599, 640), (13, 16)],
            [(79, 80), (3, 4), (79, 80), (3, 4), (39, 40), (3, 4)],
            [(327, 320), (5, 8), (327, 320), (5, 8), (647, 640), (11, 16)],
            [(21, 20), (1, 2), (21, 20), (1, 2), (167, 160), (5, 8)],
            [(29, 20), (1, 2), (29, 20), (1, 2), (23, 16), (1, 4)],
            [(47, 32), (1, 4), (47, 32), (1, 4), (463, 320), (1, 8)],
            [(59, 40), (0, 1), (59, 40), (0, 1), (29, 20), (0, 1)],
            [(47, 32), (-1, 4), (47, 32), (-1, 4), (463, 320), (-1, 8)],
            [(29, 20), (-1, 2), (29, 20), (-1, 2), (23, 16), (-1, 4)],
            [(1, 1), (-1, 2), (1, 1), (-1, 2), (1, 1), (-1, 2)],
            [(11, 20), (-1, 2), (89, 160), (-3, 8), (89, 160), (-3, 8)],
            [(1, 2), (-1, 2), (21, 40), (-1, 4), (21, 40), (-1, 4)],
            [(9, 20), (-1, 2), (81, 160), (-1, 8), (81, 160), (-1, 8)],
            [(2, 5), (-1, 2), (1, 2), (0, 1), (1, 2), (0, 1)],
            [(0, 1), (-1, 2), (1, 2), (0, 1), (1, 2), (0, 1)],
            [(-1, 1), (-1, 2), (1, 2), (0, 1), (1, 2), (0, 1)],
        ];
        for (case, (domain, fraction, limit)) in
            [(0.1, true, false), (0.1, true, true), (0.2, false, true)]
                .into_iter()
                .enumerate()
        {
            let pwl = LookupTable::smoothed_pwl(&PWL_POINTS, domain, fraction, limit)
                .expect("the reference table builds");
            assert!(!pwl.breaks_half_rule);
            let rows = x
                .iter()
                .zip(&expected)
                .map(|(&x, row)| (x, row[2 * case], row[2 * case + 1]))
                .collect::<Vec<_>>();
            check(&format!("t{}", case + 1), &pwl.table, &rows);
        }
    }

    #[test]
    fn core_law_matches_the_exact_reference_values() {
        let points = [(-1000.0, -1.5), (-100.0, -1.2), (100.0, 1.2), (1000.0, 1.5)];
        let h = [
            (-1500, 1),
            (-550, 1),
            (-540, 1),
            (-120, 1),
            (-110, 1),
            (-100, 1),
            (-90, 1),
            (0, 1),
            (90, 1),
            (199, 2),
            (100, 1),
            (401, 4),
            (110, 1),
            (120, 1),
            (550, 1),
            (1500, 1),
        ];
        // B and dB/dH for each of the two tables below, row by row.
        let expected: [[(i64, i64); 4]; 16] = [
            [(-5, 3), (1, 3000), (-5, 3), (1, 3000)],
            [(-27, 20), (1, 3000), (-27, 20), (1, 3000)],
            [(-101, 75), (1, 3000), (-101, 75), (1, 3000)],
            [(-181, 150), (1, 3000), (-181, 150), (1, 3000)],
            [(-951, 800), (13, 4000), (-361, 300), (1, 3000)],
            [(-137, 120), (37, 6000), (-5753, 4800), (37, 6000)],
            [(-2557, 2400), (109, 12000), (-27, 25), (3, 250)],
            [(0, 1), (3, 250), (0, 1), (3, 250)],
            [(2557, 2400), (109, 12000), (27, 25), (3, 250)],
            [(72867, 64000), (101, 16000), (597, 500), (3, 250)],
            [(137, 120), (37, 6000), (5753, 4800), (37, 6000)],
            [(292659, 256000), (39, 6400), (38391, 32000), (13, 4000)],
            [(951, 800), (13, 4000), (361, 300), (1, 3000)],
            [(181, 150), (1, 3000), (181, 150), (1, 3000)],
            [(27, 20), (1, 3000), (27, 20), (1, 3000)],
            [(5, 3), (1, 3000), (5, 3), (1, 3000)],
        ];
        for (case, (domain, fraction)) in [(0.1, true), (0.5, false)].into_iter().enumerate() {
            let table =
                LookupTable::smoothed_core(&points, domain, fraction).expect("the table builds");
            let rows = h
                .iter()
                .zip(&expected)
                .map(|(&h, row)| (h, row[2 * case], row[2 * case + 1]))
                .collect::<Vec<_>>();
            check(&format!("c{}", case + 1), &table, &rows);
        }
    }

    /// A double-double, for references exact far past the bound.
    #[derive(Clone, Copy)]
    struct Wide(Value, Value);

    impl Wide {
        fn of(x: Value) -> Self {
            Self(x, 0.0)
        }
        fn plus(self, other: Self) -> Self {
            let sum = self.0 + other.0;
            let virtual_other = sum - self.0;
            let error = (self.0 - (sum - virtual_other)) + (other.0 - virtual_other);
            let low = error + self.1 + other.1;
            let high = sum + low;
            Self(high, low - (high - sum))
        }
        fn times(self, other: Self) -> Self {
            let product = self.0 * other.0;
            let error = self.0.mul_add(other.0, -product);
            let low = error + self.0 * other.1 + self.1 * other.0;
            let high = product + low;
            Self(high, low - (high - product))
        }
        fn over(self, other: Self) -> Self {
            let quotient = self.0 / other.0;
            let remainder = self.plus(other.times(Self::of(-quotient)));
            let correction = remainder.0 / other.0;
            let high = quotient + correction;
            Self(high, correction - (high - quotient))
        }
        fn value(self) -> Value {
            self.0 + self.1
        }
    }

    /// Check the evaluation bound at 1001 points across every corner of
    /// `table`, against the corner law in double-double arithmetic over the
    /// law's own breakpoint, half-width and slopes.
    fn check_conditioning(name: &str, table: &LookupTable) {
        let law = law(table);
        for (index, &(d, _)) in law.corners.iter().enumerate() {
            let (x0, y0) = law.points[index + 1];
            let (below, above) = (law.slopes[index], law.slopes[index + 1]);
            let k = Wide::of(above)
                .plus(Wide::of(-below))
                .over(Wide::of(4.0).times(Wide::of(d)));
            for step in 0..=1000 {
                let x = (x0 - d) + (2.0 * d) * (step as Value / 1000.0);
                if !(x >= x0 - d && x < x0 + d) {
                    continue;
                }
                let dx = Wide::of(x).plus(Wide::of(-x0));
                let u = dx.plus(Wide::of(d));
                let exact = Wide::of(y0)
                    .plus(Wide::of(below).times(dx))
                    .plus(k.times(u).times(u))
                    .value();
                let exact_slope = Wide::of(below)
                    .plus(Wide::of(2.0).times(k).times(u))
                    .value();
                let (value, slope) = law.evaluate(x);
                let (value_bound, slope_bound) = bound(law, x);
                assert!(
                    (value - exact).abs() <= value_bound,
                    "{name} at {x}: value {value:e}, exact {exact:e}, bound {value_bound:e}"
                );
                assert!(
                    (slope - exact_slope).abs() <= slope_bound,
                    "{name} at {x}: slope {slope:e}, exact {exact_slope:e}, bound {slope_bound:e}"
                );
            }
        }
    }

    #[test]
    fn corners_far_from_zero_stay_within_the_bound() {
        let pwl = LookupTable::smoothed_pwl(
            &[(999.0, 0.0), (1000.0, 0.0), (1001.0, 1.0)],
            1e-3,
            true,
            false,
        )
        .expect("the table builds");
        check_conditioning("pwl about 1000", &pwl.table);
        let core = LookupTable::smoothed_core(&[(0.0, 0.0), (1e6, 3e6), (2e6, 2e6)], 1e-8, true)
            .expect("the table builds");
        check_conditioning("core about 1e6", &core);
        for (domain, fraction, limit) in [(0.1, true, false), (0.1, true, true), (0.2, false, true)]
        {
            let pwl = LookupTable::smoothed_pwl(&PWL_POINTS, domain, fraction, limit).unwrap();
            check_conditioning("pwl reference table", &pwl.table);
        }
    }

    /// Neighbouring corners that overlap are each used only up to the
    /// midpoint between them, so the law jumps there; ngspice warns.
    #[test]
    fn overlapping_pwl_corners_jump_at_the_midpoint_and_warn() {
        let pwl =
            LookupTable::smoothed_pwl(&[(0.0, 0.0), (1.0, 1.0), (1.15, 0.0)], 0.1, false, true)
                .expect("an overlapping table still builds");
        assert!(pwl.breaks_half_rule);
        let rows: [Row; 5] = [
            ((1, 1), (97, 120), (-17, 6)),
            ((107, 100), (6193, 12000), (-331, 60)),
            ((108, 100), (289, 600), (-17, 3)),
            ((115, 100), (1, 6), (-10, 3)),
            ((125, 100), (0, 1), (0, 1)),
        ];
        check("cut", &pwl.table, &rows);
        // The midpoint as the law computes it is within an ulp of 1.075:
        // 1.15 rounds by half an ulp and their sum by half an ulp of 2.15.
        // At it, corner 1.15 (sl=−20/3, su=0) gives 49/96 and −35/6; an ulp
        // below, corner 1 (sl=1, su=−20/3) is two ulps from its limit there,
        // 937/1920 and −137/24.
        let law = law(&pwl.table);
        let midpoint = (1.0 + 1.15) / 2.0;
        let ulp = 2.0 * half_ulp(midpoint);
        check_point(
            "cut at the midpoint",
            law,
            midpoint,
            ulp,
            49.0 / 96.0,
            -35.0 / 6.0,
        );
        let below = Value::from_bits(midpoint.to_bits() - 1);
        check_point(
            "cut below the midpoint",
            law,
            below,
            2.0 * ulp,
            937.0 / 1920.0,
            -137.0 / 24.0,
        );
    }

    #[test]
    fn non_finite_inputs_give_nan() {
        let pwl = LookupTable::smoothed_pwl(&PWL_POINTS, 0.1, true, false).unwrap();
        for x in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
            let (value, slope) =
                lookup_table_interpolate_with_derivative(x, &pwl.table, ExpressionDialect::Ngspice);
            assert!(value.is_nan() && slope.is_nan(), "{x}");
        }
    }

    #[test]
    fn pwlts_breakpoints_are_each_corner_past_zero() {
        // The first table's corners: d = 0.1 at x=0 (dropped: its lower edge
        // is at −0.1), 1 and 2, and 0.2 at 4.
        let pwl = LookupTable::smoothed_pwl(&PWL_POINTS, 0.1, true, false).unwrap();
        assert_eq!(
            law(&pwl.table).breakpoints(),
            [
                1.0 - 0.1,
                1.0,
                1.0 + 0.1,
                2.0 - 0.1,
                2.0,
                2.0 + 0.1,
                4.0 - 0.2,
                4.0,
                4.0 + 0.2
            ]
        );
    }

    #[test]
    fn core_refuses_tables_the_code_model_has_no_answer_for() {
        let repeated = [(0.0, 0.0), (1.0, 1.0), (1.0, 2.0)];
        let error = LookupTable::smoothed_core(&repeated, 0.1, true).unwrap_err();
        assert!(
            error.contains("h_array must be strictly increasing"),
            "{error}"
        );
        let close = [(0.0, 0.0), (1.0, 1.0), (1.5, 2.0)];
        let error = LookupTable::smoothed_core(&close, 0.3, false).unwrap_err();
        assert!(error.contains("input_domain=0.3"), "{error}");
        assert!(LookupTable::smoothed_core(&close, 0.3, true).is_ok());
    }
}
