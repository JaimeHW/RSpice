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

/// Use powers of two so scaling cannot erase a last-bit change. The
/// fourth power of an ordinary signal fits comfortably without scaling.
fn amplitude_scale(peak: f64) -> f64 {
    if peak == 0.0 || (1e-48..=1e48).contains(&peak) {
        1.0
    } else {
        2.0_f64.powi((peak.log2().floor() as i32).clamp(-1022, 1023))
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

/// The trace's checks, made in the first pass: an x-axis that runs one way
/// with some width, and some of it defined. Its defined span and mean.
fn first_pass(name: &str, series: &Series) -> Result<(f64, Center, f64), EvaluationError> {
    let mut peak = 0.0_f64;
    let (mut span, mut area) = (Sum::default(), Sum::default());
    let mut reference = None;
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
                let base = *reference.get_or_insert(y0);
                peak = peak.max(y0.abs()).max(y.abs());
                span.add(dx);
                area.add(dx * (y0 - base).midpoint(y - base));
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
    let center = Center {
        reference: reference.expect("positive span has a defined segment"),
        offset: area.value() / span,
    };
    if !center.offset.is_finite() {
        return Err(EvaluationError::MathError(format!(
            "{name} exceeds the available numeric range"
        )));
    }
    Ok((span, center, amplitude_scale(peak)))
}

/// The central moments of the trace, each segment integrated exactly:
/// over a segment from `a` to `b` about the mean, ∫(y − μ)ᵏ dx is
/// dx · (aᵏ + aᵏ⁻¹b + … + bᵏ) / (k + 1).
fn moments<const SHAPE: bool>(name: &str, series: &Series) -> Result<Moments, EvaluationError> {
    let (span, center, scale) = first_pass(name, series)?;
    let normalize = scale.recip();
    let (mut second, mut third, mut fourth) = (Sum::default(), Sum::default(), Sum::default());
    let mut previous: Option<(f64, f64)> = None;
    for (x, y) in series.pairs() {
        let b = center.deviation(y) * normalize;
        if let Some((x0, a)) = previous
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
        scale,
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
    let mut peak = 0.0_f64;
    let (mut count, mut sum) = (0usize, Sum::default());
    let mut center = Center::default();
    for (_, y) in series.pairs().filter(|(_, y)| y.is_finite()) {
        if count == 0 {
            center.reference = y;
        }
        count += 1;
        peak = peak.max(y.abs());
        sum.add(y - center.reference);
    }
    if count < 2 {
        return Err(EvaluationError::MathError(format!(
            "{name} of a sample needs at least two defined samples"
        )));
    }
    center.offset = sum.value() / count as f64;
    if !center.offset.is_finite() {
        return Err(EvaluationError::MathError(format!(
            "{name} exceeds the available numeric range"
        )));
    }
    let scale = amplitude_scale(peak);
    let normalize = scale.recip();
    let mut squares = Sum::default();
    for (_, y) in series.pairs().filter(|(_, y)| y.is_finite()) {
        squares.add((center.deviation(y) * normalize).powi(2));
    }
    Ok((squares.value() / (count - 1) as f64, scale))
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

fn stddev(name: &str, series: &Series, rest: &[Argument]) -> Result<RealValue, EvaluationError> {
    let (variance, scale) = variance_of(name, series, rest)?;
    Ok(RealValue::Scalar(variance.sqrt() * scale))
}

fn variance(name: &str, series: &Series, rest: &[Argument]) -> Result<RealValue, EvaluationError> {
    let (variance, scale) = variance_of(name, series, rest)?;
    Ok(RealValue::Scalar(variance * scale * scale))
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

/// The share of the trace's defined x-span over which its value is at most
/// `level`: a segment's share by where `level` cuts it, a flat one whole or
/// not at all.
fn share_at_most(series: &Series, level: f64) -> f64 {
    let (mut below, mut span) = (0.0, 0.0);
    let mut previous: Option<(f64, f64)> = None;
    for (x, y) in series.pairs() {
        if let Some((x0, y0)) = previous
            && defined(y0, y)
        {
            let dx = (x - x0).abs();
            span += dx;
            let (low, high) = (y0.min(y), y0.max(y));
            below += if high == low {
                if low <= level { dx } else { 0.0 }
            } else {
                dx * ((level - low) / (high - low)).clamp(0.0, 1.0)
            };
        }
        previous = Some((x, y));
    }
    below / span
}

/// The least level the trace is at or below for `share` of its x-span,
/// found by bisection between its extremes.
fn quantile(name: &str, series: &Series, share: f64) -> Result<f64, EvaluationError> {
    first_pass(name, series)?;
    let (mut low, mut high) = series
        .pairs()
        .filter(|(_, y)| y.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), (_, y)| {
            (low.min(y), high.max(y))
        });
    if share_at_most(series, low) >= share {
        return Ok(low);
    }
    loop {
        let middle = low.midpoint(high);
        if middle <= low || middle >= high {
            return Ok(high);
        }
        if share_at_most(series, middle) >= share {
            high = middle;
        } else {
            low = middle;
        }
    }
}

/// `median(x)` — the level the signal is at or below for half its x-span.
fn median(name: &str, series: &Series, _: &[Argument]) -> Result<RealValue, EvaluationError> {
    quantile(name, series, 0.5).map(RealValue::Scalar)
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
    quantile(name, series, percent / 100.0).map(RealValue::Scalar)
}

#[cfg(test)]
mod tests;
