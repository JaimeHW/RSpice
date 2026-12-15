//! The statistics of a signal's values: `stddev`, `variance`, `median`,
//! `percentile`, `skewness` and `kurtosis`.
//!
//! A signal is read as the trace it draws, each value weighted by the span of
//! the x-axis it holds, as `avg` and `rms` weigh them, so a densely solved
//! edge counts for its duration and not for its sample count. The moments of
//! a straight segment are integrated exactly, so they are exact for the
//! piecewise-linear trace on any grid. `stddev` and `variance` also read the
//! samples alone, unweighted, as a statistical sample divided by N − 1, as
//! ViVA's `?type "sample"` does.
//!
//! An undefined sample is a gap, as the trace is drawn around it: a segment
//! that ends on one holds no span, and the statistics are of the part that is
//! defined. A trace with nothing defined is refused, saying so.
//!
//! Every pass reads the samples through [`Series`], so a stored trace is
//! read a block at a time, however long.

use super::evaluator::EvaluationError;
use super::measures::{Argument, keyword, number};
use super::series::Series;
use super::value::RealValue;
use crate::compensated::Sum;

/// The reduction for `name`, already lower-cased.
pub(super) fn lookup(name: &str) -> Option<super::measures::Reduction> {
    Some(match name {
        "stddev" => stddev,
        "variance" => variance,
        "median" => median,
        "percentile" => percentile,
        "skewness" => skewness,
        "kurtosis" => kurtosis,
        _ => return None,
    })
}

/// Keep a DC offset separate from the mean excursion. Adding them can
/// round the mean to one endpoint when the ripple is only one ulp.
#[derive(Default)]
struct Center {
    reference: f64,
    offset: f64,
}

impl Center {
    fn deviation(&self, value: f64) -> f64 {
        (value - self.reference) - self.offset
    }
}

/// Normalize before subtracting opposite extremes, squaring, or forming a
/// mean. Use powers of two to preserve tiny variations on a large offset.
/// Adjusting only on a change of scale avoids a separate peak-finding pass.
pub(super) struct Amplitude {
    peak: f64,
    pub(super) unit: f64,
    pub(super) factor: f64,
}

impl Amplitude {
    pub(super) fn new() -> Self {
        Self {
            peak: 0.,
            unit: 1.,
            factor: 1.,
        }
    }

    /// Multiplier to bring already accumulated quantities into the new units.
    pub(super) fn include(&mut self, peak: f64) -> f64 {
        if peak <= self.peak {
            return 1.;
        }
        self.peak = peak;
        let unit = if (1e-48..=1e48).contains(&peak) {
            1.
        } else {
            // Keep only the exponent and cap the inverse at 2^1022.
            f64::from_bits(peak.to_bits() & 0x7ff0_0000_0000_0000).max(f64::MIN_POSITIVE)
        };
        if self.unit == unit {
            return 1.;
        }
        let old = self.unit;
        self.unit = unit;
        self.factor = unit.recip();
        old * self.factor
    }
}

struct CenterSum {
    reference: Option<f64>,
    sum: Sum,
    amplitude: Amplitude,
}

impl CenterSum {
    fn new() -> Self {
        Self {
            reference: None,
            sum: Sum::default(),
            amplitude: Amplitude::new(),
        }
    }

    fn add(&mut self, dx: f64, first: f64, last: f64) {
        let rescale = self.amplitude.include(first.abs().max(last.abs()));
        if rescale != 1. {
            self.sum.rescale(rescale);
        }
        let base = *self.reference.get_or_insert(first);
        let factor = self.amplitude.factor;
        let from = first * factor - base * factor;
        let to = last * factor - base * factor;
        self.sum.add(dx * from.midpoint(to));
    }

    fn center(&self, span: f64) -> Center {
        Center {
            reference: self.reference.expect("positive span has a defined segment")
                * self.amplitude.factor,
            offset: self.sum.value() / span,
        }
    }
}

struct Moments {
    scale: f64,
    second: f64,
    third: f64,
    fourth: f64,
}

/// Whether a segment from `y0` to `y1` is defined: neither end is a gap.
fn defined(y0: f64, y1: f64) -> bool {
    y0.is_finite() && y1.is_finite()
}

/// Validate the time axis and visit only segments with positive weight.
/// Percentiles need the bounds of these segments but no arithmetic mean.
fn defined_span(
    name: &str,
    series: &Series,
    mut visit: impl FnMut(f64, f64, f64),
) -> Result<f64, EvaluationError> {
    let mut span = Sum::default();
    let (mut rises, mut falls) = (false, false);
    let mut previous: Option<(f64, f64)> = None;
    let (mut count, mut undefined) = (0usize, false);
    for (x, y) in series.pairs() {
        count += 1;
        if !x.is_finite() {
            return Err(EvaluationError::MathError(format!(
                "{name} reads a trace whose x-axis has an undefined sample"
            )));
        }
        undefined |= !y.is_finite();
        if let Some((x0, y0)) = previous {
            rises |= x > x0;
            falls |= x < x0;
            if x0 != x && defined(y0, y) {
                let dx = (x - x0).abs();
                span.add(dx);
                visit(dx, y0, y);
            }
        }
        previous = Some((x, y));
    }
    if rises && falls {
        return Err(EvaluationError::MathError(format!(
            "{name} needs an x-axis that runs one way; this sweep turns back"
        )));
    }
    let span = span.value();
    if count > 0 && span == 0.0 && undefined {
        return Err(EvaluationError::MathError(format!(
            "{name} reads a trace with no defined span: its samples are undefined"
        )));
    }
    if count == 0 || span == 0.0 {
        return Err(EvaluationError::MathError(format!(
            "{name} needs a trace that spans some of its x-axis"
        )));
    }
    if !span.is_finite() {
        return Err(EvaluationError::MathError(format!(
            "{name} exceeds the available numeric range"
        )));
    }
    Ok(span)
}

/// The central moments of the trace, each segment integrated exactly:
/// over a segment from `a` to `b` about the mean, ∫(y − μ)ᵏ dx is
/// dx · (aᵏ + aᵏ⁻¹b + … + bᵏ) / (k + 1).
fn moments<const SHAPE: bool>(name: &str, series: &Series) -> Result<Moments, EvaluationError> {
    let mut sum = CenterSum::new();
    let span = defined_span(name, series, |dx, a, b| sum.add(dx, a, b))?;
    let center = sum.center(span);
    let normalize = sum.amplitude.factor;
    let (mut second, mut third, mut fourth) = (Sum::default(), Sum::default(), Sum::default());
    let mut previous: Option<(f64, f64)> = None;
    for (x, y) in series.pairs() {
        let b = center.deviation(y * normalize);
        if let Some((x0, a)) = previous
            && x != x0
            && defined(a, b)
        {
            let dx = (x - x0).abs();
            let (a2, b2) = (a * a, b * b);
            second.add(dx * (a2 + a * b + b2) / 3.0);
            if SHAPE {
                third.add(dx * (a2 * a + a2 * b + a * b2 + b2 * b) / 4.0);
                fourth.add(dx * (a2 * a2 + a2 * a * b + a2 * b2 + a * b2 * b + b2 * b2) / 5.0);
            }
        }
        previous = Some((x, b));
    }
    Ok(Moments {
        scale: sum.amplitude.unit,
        second: second.value() / span,
        third: third.value() / span,
        fourth: fourth.value() / span,
    })
}

/// Whether a `stddev` or `variance` call reads the samples as a statistical
/// sample: its second argument, `"population"` (the default) or `"sample"`.
fn reads_a_sample(name: &str, rest: &[Argument]) -> Result<bool, EvaluationError> {
    Ok(keyword(name, "type", rest, 0, &["population", "sample"])? == Some("sample"))
}

/// The unweighted variance of the defined samples, divided by N − 1.
fn sample_variance(name: &str, series: &Series) -> Result<(f64, f64), EvaluationError> {
    let mut count = 0usize;
    let mut sum = CenterSum::new();
    for (_, y) in series.pairs().filter(|(_, y)| y.is_finite()) {
        count += 1;
        sum.add(1., y, y);
    }
    if count < 2 {
        return Err(EvaluationError::MathError(format!(
            "{name} of a sample needs at least two defined samples"
        )));
    }
    let center = sum.center(count as f64);
    let normalize = sum.amplitude.factor;
    let mut squares = Sum::default();
    for (_, y) in series.pairs().filter(|(_, y)| y.is_finite()) {
        squares.add(center.deviation(y * normalize).powi(2));
    }
    Ok((squares.value() / (count - 1) as f64, sum.amplitude.unit))
}

/// Variance in scaled units and the amplitude of one unit. Keep these
/// separate until after the square root, even when variance itself would
/// underflow or overflow in the signal's original units.
fn variance_of(
    name: &str,
    series: &Series,
    rest: &[Argument],
) -> Result<(f64, f64), EvaluationError> {
    if reads_a_sample(name, rest)? {
        sample_variance(name, series)
    } else {
        moments::<false>(name, series).map(|m| (m.second, m.scale))
    }
}

fn finite(name: &str, value: f64) -> Result<RealValue, EvaluationError> {
    if value.is_finite() {
        Ok(RealValue::Scalar(value))
    } else {
        Err(EvaluationError::MathError(format!(
            "{name} exceeds the available numeric range"
        )))
    }
}

fn stddev(name: &str, series: &Series, rest: &[Argument]) -> Result<RealValue, EvaluationError> {
    let (variance, scale) = variance_of(name, series, rest)?;
    finite(name, variance.sqrt() * scale)
}

fn variance(name: &str, series: &Series, rest: &[Argument]) -> Result<RealValue, EvaluationError> {
    let (variance, scale) = variance_of(name, series, rest)?;
    finite(name, variance * scale * scale)
}

/// The standardized moment `order` (3 or 4), refused for a constant trace,
/// which has no spread to standardize by.
fn standardized(name: &str, series: &Series, order: i32) -> Result<f64, EvaluationError> {
    let moments = moments::<true>(name, series)?;
    if moments.second == 0.0 {
        return Err(EvaluationError::MathError(format!(
            "{name} of a constant trace is undefined: it has no spread"
        )));
    }
    let central = if order == 3 {
        moments.third
    } else {
        moments.fourth
    };
    Ok(central / moments.second.powf(f64::from(order) / 2.0))
}

/// `skewness(x)` — the third standardized moment: 0 for a symmetric
/// signal, positive when its values spread further above the mean.
fn skewness(name: &str, series: &Series, _: &[Argument]) -> Result<RealValue, EvaluationError> {
    standardized(name, series, 3).map(RealValue::Scalar)
}

/// `kurtosis(x)` — the fourth standardized moment, Pearson's: 3 for a
/// Gaussian, 1.5 for a sine, 1.8 for a ramp.
fn kurtosis(name: &str, series: &Series, _: &[Argument]) -> Result<RealValue, EvaluationError> {
    standardized(name, series, 4).map(RealValue::Scalar)
}

/// The cumulative distribution at a probe. Keep the span exactly at the
/// probe separate and remember where the support continues on each side.
/// Thus a plateau or a gap between levels can finish the search in one pass.
struct Probe {
    below: Sum,
    equal: Sum,
    /// Each segment spanning the probe contributes a constant density
    /// until one of its endpoints. None in a gap between levels.
    density: Option<Sum>,
    left: f64,
    right: f64,
}

fn probe(series: &Series, level: f64) -> Probe {
    let mut sample = Probe {
        below: Sum::default(),
        equal: Sum::default(),
        density: None,
        left: f64::NEG_INFINITY,
        right: f64::INFINITY,
    };
    let mut previous: Option<(f64, f64)> = None;
    for (x, y) in series.pairs() {
        if let Some((x0, y0)) = previous
            && x != x0
            && defined(y0, y)
        {
            let dx = (x - x0).abs();
            let (low, high) = (y0.min(y), y0.max(y));
            if low == level && high == level {
                sample.equal.add(dx);
            } else if high <= level {
                sample.left = sample.left.max(high);
                sample.below.add(dx);
            } else if low >= level {
                sample.right = sample.right.min(low);
            } else {
                sample.left = sample.left.max(low);
                sample.right = sample.right.min(high);
                let slope = dx / (high - low);
                // If a density underflows or the difference overflows,
                // keep bisecting instead of using an incomplete slope.
                sample
                    .density
                    .get_or_insert_default()
                    .add(if slope.is_normal() { slope } else { f64::NAN });
                sample
                    .below
                    .add(dx * super::functions::crossing(0., low, 1., high, level));
            }
        }
        previous = Some((x, y));
    }
    sample
}

/// Order finite doubles as signed integers. Reflect negative magnitudes so
/// adjacent ranks name adjacent values. The same reflection is its inverse.
fn reflect(bits: i64) -> i64 {
    if bits < 0 { bits ^ i64::MAX } else { bits }
}

fn rank_midpoint(low: f64, high: f64) -> f64 {
    let rank = |x: f64| reflect(x.to_bits() as i64);
    let left = rank(low);
    let right = rank(high);
    // Floor, including for negative sums. Every split excludes at least
    // the upper endpoint, even when the bounds are adjacent.
    let middle = (left & right) + ((left ^ right) >> 1);
    f64::from_bits(reflect(middle) as u64)
}

/// On a monotone trace the inverse CDF is a time lookup. Count only
/// defined spans. At a vertical step choose its lower endpoint, including
/// when stored in descending order.
fn monotone_quantile(series: &Series, target: f64, span: f64, up: bool) -> f64 {
    let mut elapsed = Sum::default();
    let mut previous: Option<(f64, f64)> = None;
    let mut last = 0.;
    for (x, y) in series.pairs() {
        if let Some((x0, y0)) = previous
            && x != x0
            && defined(y0, y)
        {
            let from = elapsed.value();
            elapsed.add((x - x0).abs());
            let to = elapsed.value();
            if up && target <= to {
                return super::functions::crossing(y0, from, y, to, target);
            }
            if !up && target > span - to {
                return super::functions::crossing(y, span - to, y0, span - from, target);
            }
            last = y;
        }
        previous = Some((x, y));
    }
    last
}

/// Least amplitude whose cumulative duration reaches the requested share.
/// A zero plateau gets an immediate probe. Bisection on the binary64 rank,
/// not the amplitude, then takes at most 64 passes even across subnormals.
fn quantile(name: &str, series: &Series, percent: f64) -> Result<f64, EvaluationError> {
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut up, mut down, mut previous) = (true, true, None);
    let span = defined_span(name, series, |_, a, b| {
        up &= a <= b && previous.is_none_or(|last| last <= a);
        down &= a >= b && previous.is_none_or(|last| last >= a);
        previous = Some(b);
        low = low.min(a).min(b);
        high = high.max(a).max(b);
    })?;
    // Multiply before dividing so percentages of integral durations are
    // exact at a step. For example, 100 * (55 / 100) rounds above 55.
    let target = if span <= f64::MAX / 100. {
        span * percent / 100.
    } else {
        span * (percent / 100.)
    };
    if target == 0. || low == high {
        return Ok(low);
    }
    if percent == 100. {
        return Ok(high);
    }
    if up || down {
        return Ok(monotone_quantile(series, target, span, up));
    }
    let mut zero = low <= 0. && high > 0.;
    while low < high {
        let level = if zero {
            zero = false;
            0.
        } else {
            rank_midpoint(low, high)
        };
        let mut p = probe(series, level);
        let below = p.below.value();
        if below == target {
            return Ok(if p.density.is_some() { level } else { p.left });
        }
        let search_left = below > target;
        if !search_left {
            p.below.add(p.equal.value());
            if p.below.value() >= target {
                return Ok(level);
            }
        }
        if let Some(density) = p.density {
            // The distribution is exactly linear up to the nearest
            // segment endpoint. Invert it directly only inside that
            // interval. At a boundary the plateau tie rule still applies.
            let answer = level + (target - p.below.value()) / density.value();
            if p.left < answer && answer < p.right && low <= answer && answer <= high {
                return Ok(answer);
            }
            if search_left {
                high = level;
            } else {
                low = level.next_up();
            }
        } else if search_left {
            high = p.left;
        } else {
            low = p.right.max(level.next_up());
        }
    }
    Ok(low)
}

/// `median(x)` — the level the signal is at or below for half its x-span.
fn median(name: &str, series: &Series, _: &[Argument]) -> Result<RealValue, EvaluationError> {
    quantile(name, series, 50.).map(RealValue::Scalar)
}

/// `percentile(x, p)` — the level the signal is at or below for `p` percent
/// of its x-span.
fn percentile(
    name: &str,
    series: &Series,
    rest: &[Argument],
) -> Result<RealValue, EvaluationError> {
    let Some(percent) = number(name, "percentage", rest, 0)? else {
        return Err(EvaluationError::MathError(format!(
            "{name} needs the percentage of the trace to read the level of"
        )));
    };
    if !(0.0..=100.0).contains(&percent) {
        return Err(EvaluationError::MathError(format!(
            "{name} takes a percentage from 0 to 100, not {percent}"
        )));
    }
    quantile(name, series, percent).map(RealValue::Scalar)
}

#[cfg(test)]
mod tests;
