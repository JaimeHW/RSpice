//! Two waveforms read together, each at every X the other holds.
//!
//! A walk goes forward once over both axes at the same time. It stops at
//! every X either waveform has a sample at, inside the stretch both cover, and
//! reads the one that has no sample there between its own two samples. So
//! nothing either waveform holds in that stretch is passed over, whatever
//! steps the two were solved in, and the time it takes grows with the number
//! of samples and no faster. Whatever compares one waveform with another reads
//! them through it.

use crate::interpolation::linear_between;
use crate::visualization_document::ComparisonCoverage;
use crate::waveform_comparison::AxisWarp;

/// One waveform as a walk reads it: finite samples on an axis that ascends
/// strictly.
#[derive(Debug, Clone, Copy)]
pub struct Curve<'a> {
    pub x: &'a [f64],
    pub y: &'a [f64],
    /// How the waveform runs between two of its samples.
    pub warp: AxisWarp,
}

impl<'a> Curve<'a> {
    /// The waveform `y` over `x`, drawn between its samples as its axis is
    /// spaced.
    #[must_use]
    pub fn new(x: &'a [f64], y: &'a [f64]) -> Self {
        Self {
            x,
            y,
            warp: AxisWarp::of(x),
        }
    }
}

/// How two waveforms are held against each other.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WalkRule {
    /// How far the baseline is moved along X before it is read.
    pub baseline_shift: f64,
    /// Whether the values are angles in degrees, where 180 and -180 are one
    /// value: the two are then read the short way round.
    pub degrees: bool,
}

/// Both waveforms at one X of the candidate's axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WalkRow {
    pub x: f64,
    pub baseline: f64,
    /// The candidate's value; of two angles, the turn of it nearest the
    /// baseline's.
    pub candidate: f64,
}

impl WalkRow {
    /// Candidate minus baseline.
    #[must_use]
    pub fn difference(&self) -> f64 {
        self.candidate - self.baseline
    }
}

/// Whether `unit` is an angle in degrees, as a phase is.
#[must_use]
pub fn is_degrees(unit: Option<&str>) -> bool {
    unit.is_some_and(|unit| {
        ["\u{b0}", "deg", "degree", "degrees"]
            .iter()
            .any(|degrees| unit.trim().eq_ignore_ascii_case(degrees))
    })
}

/// `angle` as the turn of it between -180 and 180 degrees. One already there
/// is returned as it is.
pub(crate) fn short_way(angle: f64) -> f64 {
    if angle.abs() <= 180.0 {
        angle
    } else {
        angle - 360.0 * (angle / 360.0).round()
    }
}

/// `angles`, in degrees, each on the turn nearest the one before it, so that
/// a line between two of them never runs the long way round. A missing sample
/// stays missing.
pub(crate) fn unwrapped(angles: &[f64]) -> Vec<f64> {
    let mut before = None;
    angles
        .iter()
        .map(|&angle| {
            if !angle.is_finite() {
                return angle;
            }
            let turned = before.map_or(angle, |before| nearest_turn(angle, before));
            before = Some(turned);
            turned
        })
        .collect()
}

/// `curve` at `x` on its own axis, where `next` is its first sample at or
/// after `x`.
pub(crate) fn between(curve: Curve<'_>, next: usize, x: f64, degrees: bool) -> f64 {
    let (from, to) = (next - 1, next);
    let (x0, x1) = (curve.x[from], curve.x[to]);
    let y0 = curve.y[from];
    let y1 = if degrees {
        y0 + short_way(curve.y[to] - y0)
    } else {
        curve.y[to]
    };
    // A shifted X can round past the sample it lies beside.
    let x = x.clamp(x0, x1);
    match curve.warp {
        AxisWarp::Linear => linear_between(x0, x1, y0, y1, x),
        AxisWarp::Log => linear_between(x0.ln(), x1.ln(), y0, y1, x.ln()),
    }
}

/// Read `candidate` and `baseline` at every X either has a sample at, in
/// order along X and inside the stretch both cover, and give each row to
/// `row`. The answer is that stretch, and how much of each waveform lies in
/// it; `None` when the two share no X at all, and then `row` is never called.
pub fn walk(
    candidate: Curve<'_>,
    baseline: Curve<'_>,
    rule: WalkRule,
    mut row: impl FnMut(WalkRow),
) -> Option<ComparisonCoverage> {
    let shift = rule.baseline_shift;
    let (candidate_x, baseline_x) = (candidate.x, baseline.x);
    let first = candidate_x.first()?.max(baseline_x.first()? + shift);
    let last = candidate_x.last()?.min(baseline_x.last()? + shift);
    if first.partial_cmp(&last)?.is_gt() {
        return None;
    }
    let candidate_from = candidate_x.partition_point(|x| *x < first);
    let baseline_from = baseline_x.partition_point(|x| x + shift < first);
    let (mut at, mut under) = (candidate_from, baseline_from);
    loop {
        let own = candidate_x.get(at).copied().filter(|x| *x <= last);
        let other = baseline_x
            .get(under)
            .map(|x| x + shift)
            .filter(|x| *x <= last);
        let x = match (own, other) {
            (Some(own), Some(other)) => own.min(other),
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => break,
        };
        let candidate_value = if own == Some(x) {
            candidate.y[at]
        } else {
            between(candidate, at, x, rule.degrees)
        };
        let baseline_value = if other == Some(x) {
            baseline.y[under]
        } else {
            between(baseline, under, x - shift, rule.degrees)
        };
        row(WalkRow {
            x,
            baseline: baseline_value,
            candidate: if rule.degrees {
                nearest_turn(candidate_value, baseline_value)
            } else {
                candidate_value
            },
        });
        at += usize::from(own == Some(x));
        under += usize::from(other == Some(x));
    }
    Some(ComparisonCoverage {
        first,
        last,
        candidate_rows: at - candidate_from,
        candidate_samples: candidate_x.len(),
        baseline_rows: under - baseline_from,
        baseline_samples: baseline_x.len(),
    })
}

/// `curve` at `x` on its own axis, read as [`walk`] reads it. `None` past its
/// ends: nothing is extrapolated.
#[must_use]
pub fn value_at(curve: Curve<'_>, x: f64, degrees: bool) -> Option<f64> {
    let next = curve.x.partition_point(|sample| *sample < x);
    if *curve.x.get(next)? == x {
        Some(curve.y[next])
    } else {
        (next > 0).then(|| between(curve, next, x, degrees))
    }
}

/// Both waveforms at `x` of the candidate's axis, read as [`walk`] reads
/// them; `None` where either has no value.
#[must_use]
pub fn row_at(
    candidate: Curve<'_>,
    baseline: Curve<'_>,
    rule: WalkRule,
    x: f64,
) -> Option<WalkRow> {
    let candidate = value_at(candidate, x, rule.degrees)?;
    let baseline = value_at(baseline, x - rule.baseline_shift, rule.degrees)?;
    Some(WalkRow {
        x,
        baseline,
        candidate: if rule.degrees {
            nearest_turn(candidate, baseline)
        } else {
            candidate
        },
    })
}

/// The turn of `angle` nearest `reference`, in degrees.
pub(crate) fn nearest_turn(angle: f64, reference: f64) -> f64 {
    let difference = angle - reference;
    if difference.abs() <= 180.0 {
        angle
    } else {
        reference + short_way(difference)
    }
}

/// Where two waveforms differ most, and the stretch it was looked for in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LargestDifference {
    pub row: WalkRow,
    pub coverage: ComparisonCoverage,
}

/// The largest difference between two waveforms over the stretch both cover:
/// the first place of it, when there are several.
#[must_use]
pub fn largest_difference(
    candidate: Curve<'_>,
    baseline: Curve<'_>,
    rule: WalkRule,
) -> Option<LargestDifference> {
    let mut largest: Option<WalkRow> = None;
    let coverage = walk(candidate, baseline, rule, |row| {
        if largest.is_none_or(|worst| row.difference().abs() > worst.difference().abs()) {
            largest = Some(row);
        }
    })?;
    Some(LargestDifference {
        row: largest?,
        coverage,
    })
}

#[cfg(test)]
mod tests;
