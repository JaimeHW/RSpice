//! The arrivals of an entry: the delays after which a wave that comes in at
//! one port leaves at another, told apart by when they come.
//!
//! A long line sends a pulse out of its far end once, and out of its near end
//! at once and again after the round trip. Between two arrivals nothing
//! comes, so the entry is a sum of short responses, each behind a delay of its
//! own. No single delay taken out makes that smooth, and poles alone follow
//! the ripple of one arrival against another turn by turn.
//!
//! The entry's response in time is found by a windowed transform of its
//! samples, and each of its peaks above what the tolerance and the noise hide
//! is one arrival. Its delay is the floor of the group delay of what the
//! transform gives back from around that peak alone.
//!
//! Samples `Δω` apart give a response that repeats every `2π/Δω`: a delay
//! over half of that reads as a negative one, and one over the whole of it as
//! a short one. Data that shows anything after half of it has too few points
//! to tell its delays, and none are taken from it. A line longer than the
//! whole of it shows nothing there when the samples are at multiples of `Δω`:
//! they are then also those of a shorter line with the same loss, echoes and
//! all, and the shorter one is what is fitted.

use super::delay;
use num_complex::Complex64;
use std::f64::consts::{PI, TAU};

/// The chance that noise alone makes a peak of an entry's response that is
/// taken for an arrival, or a sample further off than its noise is taken to
/// reach.
const FALSE_ALARM: f64 = 1e-3;

/// How much before the floor of its group delay an arrival is taken, as its
/// turn at the top of the band: a quarter, the most one pole turns. Poles add
/// what delay is left out, but take none away: behind too long a delay the
/// arrival would have to come before its cause, and a model that follows it
/// in the band gains above it.
const EARLY: f64 = std::f64::consts::FRAC_PI_2;

/// Points of the response in time for each step of its resolution `2π/B`: a
/// peak falls within an eighth of a step of one of them.
const OVERSAMPLING: f64 = 4.0;

/// The response in time of one entry sampled at `omega`.
struct Pulse {
    /// The first time, and the step from one to the next.
    start: f64,
    step: f64,
    values: Vec<Complex64>,
    /// How far from an arrival its peak reaches.
    reach: f64,
}

/// The longest delay samples at `omega` tell: half a turn between two.
pub(super) fn longest(omega: &[f64]) -> f64 {
    PI / omega.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max)
}

/// What an entry's response in time shows.
#[derive(Debug, Clone)]
pub(super) struct Arrivals {
    /// The delays of its arrivals, ascending.
    pub delays: Vec<f64>,
    /// What the noise in a sample is not expected to exceed anywhere in it.
    pub noise: f64,
    /// Whether a closer look could show more: it was the tolerance, not the
    /// noise, that ended this one.
    pub deeper: bool,
}

/// The arrivals of an entry with the samples `values` at `omega` (ascending,
/// normalised to the top of the band) and the weights `weights`, the
/// reciprocals of their tolerances. `None` when the samples are too far apart
/// to tell them.
///
/// A window over the whole band is all but zero at its ends, and a wave that
/// only low frequencies carry, as a lossy line's reflections are, is lost in
/// it. So the lower half of the band is looked at too, and its half in turn,
/// as far as the samples tell two arrivals apart there; what stands clear of
/// the arrivals already found is one more.
///
/// [`Found::closer`] looks under the tolerance.
pub(super) fn find(omega: &[f64], values: &[Complex64], weights: &[f64]) -> Option<Found> {
    let mut found = look(omega, values, weights, 1.0)?;
    found.lower_halves(found.reach, omega, values, weights, 1.0)?;
    Some(found)
}

/// The arrivals found so far, or what one window shows.
#[derive(Clone)]
pub(super) struct Found {
    pub arrivals: Arrivals,
    /// When each arrival peaks.
    peaks: Vec<f64>,
    /// How far from an arrival its peak reaches.
    reach: f64,
}

impl Found {
    /// Look again, down to `level` times the tolerance: an arrival over the
    /// tolerance at the top of the band alone is lost in the window, and
    /// shows further down.
    pub fn closer(
        &mut self,
        omega: &[f64],
        values: &[Complex64],
        weights: &[f64],
        level: f64,
    ) -> Option<()> {
        let whole = look(omega, values, weights, level)?;
        let reach = whole.reach;
        self.arrivals.deeper = whole.arrivals.deeper;
        self.add(whole);
        self.lower_halves(reach, omega, values, weights, level)
    }

    /// Add what the lower half of the band shows, and its half in turn, after
    /// a window over all of it whose peaks reach as far as `reach`.
    fn lower_halves(
        &mut self,
        reach: f64,
        omega: &[f64],
        values: &[Complex64],
        weights: &[f64],
        level: f64,
    ) -> Option<()> {
        let mut count = omega.len();
        while reach < longest(&omega[..count]) {
            let half = 0.5 * omega[count - 1];
            count = omega.partition_point(|&w| w <= half);
            if count < 3 {
                break;
            }
            let part = look(&omega[..count], &values[..count], &weights[..count], level)?;
            if part.reach >= longest(&omega[..count]) {
                break;
            }
            self.add(part);
        }
        Some(())
    }

    /// Add the arrivals of `other` that stand clear of these. Their peaks tell
    /// them apart: an arrival can begin as far before its peak as the peak
    /// reaches.
    fn add(&mut self, other: Self) {
        for (delay, peak) in other.arrivals.delays.into_iter().zip(other.peaks) {
            let clear = |known: &f64| (peak - known).abs() >= other.reach;
            if self.peaks.iter().all(clear) {
                let delays = &mut self.arrivals.delays;
                let at = delays.partition_point(|&known| known <= delay);
                delays.insert(at, delay);
                self.peaks.insert(at, peak);
            }
        }
    }
}

/// [`find`], by one window over all of `omega`, down to `level` times the
/// tolerance.
fn look(omega: &[f64], values: &[Complex64], weights: &[f64], level: f64) -> Option<Found> {
    let largest = values.iter().map(|v| v.norm()).fold(0.0, f64::max);
    // An arrival under the tolerance at every sample makes none of them miss.
    let hidden = level / weights.iter().copied().fold(0.0, f64::max);
    if omega.len() < 3 || largest <= hidden {
        return Some(Found {
            arrivals: Arrivals {
                delays: vec![0.0],
                noise: 0.0,
                deeper: largest > 0.0,
            },
            peaks: vec![0.0],
            reach: 0.0,
        });
    }
    let window = Window::new(omega, largest / hidden);
    let longest = longest(omega);
    let period = 2.0 * longest;
    let pulse = window.pulse(omega, values, period);
    let sizes: Vec<f64> = pulse.values.iter().map(|v| v.norm()).collect();
    // Nothing arrives in the second half of the period, so what is there is
    // noise. The sizes of noise follow a Rayleigh distribution: half of them
    // are under `√(ln 2)` times their root mean square, and of `n` all but
    // for a chance of `p` under `√(ln(n/p))` times it.
    let time = |k: usize| pulse.start + k as f64 * pulse.step;
    let mut quiet: Vec<f64> = (0..sizes.len())
        .filter(|&k| time(k) > longest && time(k) < period - pulse.reach)
        .map(|k| sizes[k])
        .collect();
    quiet.sort_by(f64::total_cmp);
    let median = quiet.get(quiet.len() / 2).copied().unwrap_or(0.0);
    let highest = median * ((omega.len() as f64 / FALSE_ALARM).ln() / 2.0_f64.ln()).sqrt();
    // The transform adds the samples' noise by its weights.
    let noise = highest / window.weights.iter().map(|w| w * w).sum::<f64>().sqrt();
    let floor = hidden.max(highest);
    let mut peaks: Vec<usize> = (1..sizes.len() - 1)
        .filter(|&k| sizes[k] > floor && sizes[k] >= sizes[k - 1] && sizes[k] > sizes[k + 1])
        .collect();
    let every = peaks.clone();
    peaks.sort_by(|&a, &b| sizes[b].total_cmp(&sizes[a]));
    // Two closer than a peak reaches are one.
    let apart = pulse.reach / pulse.step;
    let mut kept: Vec<usize> = Vec::new();
    // Side lobes and noise ripple what trails after an arrival, by the floor
    // up and down. A peak that stands no further above the dips between it and
    // the larger ones is theirs.
    let clear = |peak: usize, other: usize| {
        let between = &sizes[peak.min(other)..=peak.max(other)];
        let dip = between.iter().copied().fold(f64::INFINITY, f64::min);
        sizes[peak] - dip > 2.0 * floor
    };
    for peak in peaks {
        if kept
            .iter()
            .all(|&other| peak.abs_diff(other) as f64 >= apart && clear(peak, other))
        {
            kept.push(peak);
        }
    }
    kept.sort_unstable();
    if kept.iter().any(|&k| time(k) > longest) {
        return None;
    }
    let mut delays: Vec<f64> = Vec::with_capacity(kept.len());
    let mut peaks = Vec::with_capacity(kept.len());
    for (i, &peak) in kept.iter().enumerate() {
        // The peak's own share of the response: where it stands above the
        // floor, no further than the least point before the next peak.
        let mut from = if i > 0 { kept[i - 1] } else { 0 };
        let mut to = kept.get(i + 1).copied().unwrap_or(sizes.len() - 1);
        from = (from..=peak)
            .min_by(|&a, &b| sizes[a].total_cmp(&sizes[b]))
            .unwrap_or(peak);
        to = (peak..=to)
            .min_by(|&a, &b| sizes[a].total_cmp(&sizes[b]))
            .unwrap_or(peak);
        let dip = from;
        while from < peak && sizes[from] <= floor {
            from += 1;
        }
        while to > peak && sizes[to] <= floor {
            to -= 1;
        }
        let share = &pulse.values[from..=to];
        // Its spectrum, turned back by the peak's own time so that what is
        // left turns little from sample to sample. It is read where the
        // window is over half its height: nearer the ends of the band there
        // is less of the arrival in it than of what the cut at the floor left
        // out.
        let start = (from as f64 - peak as f64) * pulse.step;
        let (inside, share): (Vec<f64>, Vec<Complex64>) = omega
            .iter()
            .zip(&window.shape)
            .filter(|&(_, &shape)| shape >= 0.5)
            .map(|(&w, _)| (w, series(share, -w * start, -w * pulse.step)))
            .unzip();
        let early = delay::floor(&inside, &share, 0.0).map_or(0.0, |floor| floor.delay);
        // Arrivals closer than the transform tells apart are taken as one,
        // whose group delay is their mean. Its leading edge is the first
        // one's: how long before its peak a single arrival rises is known.
        let first = every
            .iter()
            .copied()
            .find(|&k| k >= from && k as f64 > peak as f64 - apart)
            .unwrap_or(peak);
        let level = (sizes[first] * floor).sqrt();
        let edge = (dip..first).rev().find(|&k| sizes[k] < level).map(|k| {
            let share = (level / sizes[k]).ln() / (sizes[k + 1] / sizes[k]).ln();
            let rise = window.rise(omega, level / sizes[first], pulse.reach, pulse.step);
            (k as f64 - peak as f64 + share) * pulse.step + rise
        });
        let early = edge.map_or(early, |edge| early.min(edge));
        let delay = time(peak) + early - EARLY / omega[omega.len() - 1];
        // Half a turn across the band is left to the poles.
        let delay = if delay < PI { 0.0 } else { delay };
        if delays.last().is_none_or(|&last| delay > last) {
            delays.push(delay);
            peaks.push(time(peak));
        }
    }
    if delays.is_empty() {
        delays.push(0.0);
        peaks.push(0.0);
    }
    Some(Found {
        arrivals: Arrivals {
            delays,
            noise,
            deeper: highest < hidden,
        },
        peaks,
        reach: pulse.reach,
    })
}

/// `Σ values·e^{jω·time}` at `count` times `step` apart from `start`.
fn transform(
    omega: &[f64],
    values: &[Complex64],
    start: f64,
    step: f64,
    count: usize,
) -> Vec<Complex64> {
    let mut sums = vec![Complex64::ZERO; count];
    for (&w, value) in omega.iter().zip(values) {
        let turn = Complex64::from_polar(1.0, w * step);
        let mut term = value * Complex64::from_polar(1.0, w * start);
        for sum in &mut sums {
            *sum += term;
            term *= turn;
        }
    }
    sums
}

/// `Σ terms[k]·e^{j(first + k·step)}`.
fn series(terms: &[Complex64], first: f64, step: f64) -> Complex64 {
    let turn = Complex64::from_polar(1.0, step);
    terms
        .iter()
        .rev()
        .fold(Complex64::ZERO, |sum, term| sum * turn + term)
        * Complex64::from_polar(1.0, first)
}

/// A Kaiser window over the band.
struct Window {
    beta: f64,
    band: f64,
    /// Its height at each sample.
    shape: Vec<f64>,
    /// Each sample's weight in the transform, one in all.
    weights: Vec<f64>,
}

impl Window {
    /// The narrowest whose side lobes are `range` times under the peak
    /// (Kaiser and Schafer 1980).
    fn new(omega: &[f64], range: f64) -> Self {
        let decibels = 20.0 * range.log10();
        let beta = if decibels > 60.0 {
            0.12438 * (decibels + 6.3)
        } else if decibels > 13.26 {
            0.76609 * (decibels - 13.26).powf(0.4) + 0.09834 * (decibels - 13.26)
        } else {
            0.0
        };
        let (first, last) = (omega[0], omega[omega.len() - 1]);
        let band = last - first;
        let shape: Vec<f64> = omega
            .iter()
            .map(|w| {
                let x = 2.0 * (w - first) / band - 1.0;
                bessel_i0(beta * (1.0 - x * x).max(0.0).sqrt()) / bessel_i0(beta)
            })
            .collect();
        let mut weights: Vec<f64> = (0..omega.len())
            .map(|i| {
                let before = omega[i.saturating_sub(1)];
                let after = omega[(i + 1).min(omega.len() - 1)];
                shape[i] * 0.5 * (after - before)
            })
            .collect();
        let total: f64 = weights.iter().sum();
        weights.iter_mut().for_each(|w| *w /= total);
        Self {
            beta,
            band,
            shape,
            weights,
        }
    }

    /// How long before its peak the response to a single arrival, seen every
    /// `step`, passes `level` times it.
    fn rise(&self, omega: &[f64], level: f64, reach: f64, step: f64) -> f64 {
        let ones: Vec<Complex64> = self.weights.iter().map(|&w| w.into()).collect();
        let step = 0.25 * step;
        let edge = transform(omega, &ones, 0.0, step, (reach / step).ceil() as usize);
        let sizes: Vec<f64> = edge.iter().map(|v| v.norm()).collect();
        let after = sizes
            .iter()
            .position(|&size| size < level)
            .unwrap_or(sizes.len());
        if after == 0 || after == sizes.len() {
            return reach;
        }
        let share = (sizes[after - 1] / level).ln() / (sizes[after - 1] / sizes[after]).ln();
        (after as f64 - 1.0 + share) * step
    }

    /// The response in time of `values`, over one `period` from as far
    /// before zero as a peak at zero reaches.
    fn pulse(&self, omega: &[f64], values: &[Complex64], period: f64) -> Pulse {
        let reach = 2.0 * (PI * PI + self.beta * self.beta).sqrt() / self.band;
        let step = TAU / (self.band * OVERSAMPLING);
        let weighted: Vec<Complex64> = values
            .iter()
            .zip(&self.weights)
            .map(|(v, w)| v * w)
            .collect();
        let count = (period / step).floor() as usize;
        Pulse {
            start: -reach,
            step,
            values: transform(omega, &weighted, -reach, step, count),
            reach,
        }
    }
}

/// The modified Bessel function of the first kind of order zero, by its
/// series.
fn bessel_i0(x: f64) -> f64 {
    let quarter = 0.25 * x * x;
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1.. {
        term *= quarter / f64::from(k * k);
        sum += term;
        if term <= f64::EPSILON * sum {
            break;
        }
    }
    sum
}
