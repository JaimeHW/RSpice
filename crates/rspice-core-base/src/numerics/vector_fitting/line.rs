//! A transmission line given by formulas, as two small rational functions.
//!
//! The scattering matrix of a line is hard to fit as a whole: every echo
//! turns its phase again. What the line is made of is smooth. With `R` the
//! characteristic impedance at DC, each end of the line has the reflection
//! `G = (Z - R)/(Z + R)` between the impedance at a frequency and `R`, and
//! the two ends are joined by the propagation factor `H = e^{-γl}`, most of
//! whose phase is a delay. This module fits those two, and the line's
//! equations put them together exactly.
//!
//! Closed-form line models are not causal: their impedance is real and
//! changes with frequency, and their losses come without the phase that a
//! causal line has with them. No passive model is exactly theirs, so the fit
//! is the closest one found, and says how far it is ([`LineReport`]).
//! Leaving some of the delay to the poles lets `H` follow the formulas
//! closely all the same, as its response may then begin before the wave's
//! own arrival.
//!
//! **Passivity.** Seen from both ends alike, and from both ends opposed, the
//! line reflects `(G ± H)/(1 ± G·H)`. Neither exceeds 1 exactly when
//!
//! ```text
//! |H|² + k·|Im H| ≤ 1,    k = 4·|Im G|/(1 - |G|²),    |G| < 1
//! ```
//!
//! which, for a given `G`, asks `H` to lie in two discs at each frequency.
//! With the poles fixed that is a convex limit on the residues, so the
//! closest passive model for those poles is found directly ([`Bounded`]).

use super::dense::{self, Matrix};
use super::{FitError, Pole, basis, eigenvalues, poll};
use crate::abort_signal::AbortSignal;
use num_complex::Complex64;

/// A rational function of `s/ω₀` with real coefficients: `Σ c_n·φ_n + d` in
/// the real partial-fraction basis of its poles.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Filter {
    pub poles: Vec<Pole>,
    pub c: Vec<f64>,
    pub d: f64,
}

impl Filter {
    /// The number of states.
    pub fn order(&self) -> usize {
        self.c.len()
    }

    /// Its value at `s = j·x`, in scaled frequency.
    pub fn at(&self, x: f64) -> Complex64 {
        let mut row = Vec::with_capacity(self.order());
        basis::evaluate(&self.poles, Complex64::new(0.0, x), &mut row);
        row.iter()
            .zip(&self.c)
            .map(|(phi, c)| phi * c)
            .sum::<Complex64>()
            + self.d
    }

    /// Its state matrix and input vector; the coefficients are the output
    /// row.
    pub fn realisation(&self) -> (Vec<Vec<f64>>, Vec<f64>) {
        basis::realisation(&self.poles)
    }
}

/// A line over its band, at [`sample_points`].
#[derive(Debug, Clone, Copy)]
pub struct LineSamples<'a> {
    /// `(Z - R)/(Z + R)`, which is real as the formulas' impedance is, and
    /// zero at DC.
    pub reflection: &'a [f64],
    /// The attenuation of the whole line, in nepers.
    pub loss: &'a [f64],
    /// The phase of the whole line, in radians.
    pub phase: &'a [f64],
}

/// A passive model of a line in scaled frequency `x = f/band`.
#[derive(Debug, Clone, PartialEq)]
pub struct LineModel {
    /// The reflection `G` at each end.
    pub reflection: Filter,
    /// The propagation factor with `delay` taken out of it.
    pub through: Filter,
    /// The delay taken out, in units of `1/ω₀`.
    pub delay: f64,
    pub report: LineReport,
}

impl LineModel {
    /// The propagation factor at `x`, its delay included.
    pub fn propagation(&self, x: f64) -> Complex64 {
        self.through.at(x) * Complex64::from_polar(1.0, -x * self.delay)
    }

    /// Whether this model is worth more poles than `other`: a wider band, or
    /// a quarter less error.
    fn better_than(&self, other: &Self) -> bool {
        self.report.band > 1.2 * other.report.band
            || (self.report.band >= other.report.band
                && self.report.worst() < 0.75 * other.report.worst())
    }

    /// Within the error aimed for, over the whole band.
    fn serves(&self) -> bool {
        self.report.band >= 1.0 && self.report.worst() <= 1.0
    }
}

/// How close a line's model comes to its formulas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineReport {
    /// The largest error of the line's own reflection referred to `R`, as a
    /// multiple of the error aimed for ([`tolerance`]).
    pub near: f64,
    /// The same of what passes the line, whose phase may be off by a
    /// thousandth of itself more.
    pub across: f64,
    /// The share of the band the model follows; above it the line only stays
    /// passive.
    pub band: f64,
    /// The largest error of a scattering entry in the band followed.
    pub largest_error: f64,
}

impl LineReport {
    /// The larger of the two errors.
    pub fn worst(&self) -> f64 {
        self.near.max(self.across)
    }
}

/// The error aimed for at `x`: a thousandth at low frequency, and two
/// hundredths more at the top of the band, where the formulas themselves are
/// no better.
pub fn tolerance(x: f64) -> f64 {
    0.001 + 0.02 * x * x
}

/// Half the points spread by ratio and half evenly, up to the band's top.
pub fn sample_points() -> Vec<f64> {
    const HALF: usize = 90;
    const LOWEST: f64 = 1e-5;
    let mut points: Vec<f64> = (0..HALF)
        .map(|i| LOWEST.powf(1.0 - i as f64 / (HALF - 1) as f64))
        .chain((1..HALF).map(|i| i as f64 / HALF as f64))
        .collect();
    points.sort_by(f64::total_cmp);
    points.dedup_by(|a, b| (*a - *b).abs() < 1e-3 * *b);
    points
}

/// Points past the band, where a model is only asked to be small, weakly.
fn points_past_the_band() -> impl Iterator<Item = f64> {
    (0..36)
        .map(|i| 1.04 + 0.033 * f64::from(i))
        .chain((0..18).map(|i| 2.3 * 1.1_f64.powi(i)))
}

/// The weight of a sample past the band.
const PAST_WEIGHT: f64 = 1.0;

/// The reflection's poles. Its shape against `x` is much the same for every
/// geometry, so one set serves them all, found by a search over substrates
/// from 3.7 to 9.8 and strips from 0.05 to 20 heights wide.
const REFLECTION_POLES: [Pole; 2] = [
    Pole::Pair(Complex64::new(-0.718, 1.791)),
    Pole::Pair(Complex64::new(-0.126, 1.338)),
];

/// The bounds tried for the reflection past the band. A loose one lets it
/// follow the band more closely, a tight one asks less loss of a short line.
/// No reflection at all is tried as well, which serves a line too short for
/// it to show.
const REFLECTION_BOUNDS: [f64; 3] = [0.15, 0.3, 0.6];

/// The phase, in radians, that each pole of the propagation factor follows.
const PHASE_PER_POLE: f64 = 2.2;

/// How far inside its limit a model is kept, over the frequency squared near
/// DC, where a line passes everything.
const MARGIN: f64 = 1e-5;

/// Fit a line's two pieces.
pub fn fit_line(samples: &LineSamples<'_>, abort: &dyn AbortSignal) -> Result<LineModel, FitError> {
    let line = Line::new(samples)?;
    if let Some(model) = line.pure_delay() {
        return Ok(model);
    }
    let turn = *line.phase.last().unwrap_or(&0.0);
    let orders: &[usize] = if turn < 1.0 {
        &[1, 2, 3, 4, 6]
    } else if turn < 6.0 {
        &[4, 6, 8, 12]
    } else if turn < 20.0 {
        &[8, 12, 16, 24]
    } else {
        &[16, 24, 32, 48]
    };
    let reflections = line.reflections(abort)?;
    let mut best: Option<LineModel> = None;
    for &order in orders {
        poll(abort)?;
        let Some(model) = line.model(order, &reflections, abort)? else {
            continue;
        };
        // More poles are worth their states only for a clear gain.
        if best.as_ref().is_some_and(|best| !model.better_than(best)) {
            break;
        }
        let serves = model.serves();
        best = Some(model);
        if serves {
            break;
        }
    }
    best.ok_or_else(|| FitError::Shape("no passive model of the line was found".into()))
}

struct Line {
    x: Vec<f64>,
    reflection: Vec<f64>,
    phase: Vec<f64>,
    /// `e^{-γl}`.
    propagation: Vec<Complex64>,
    /// Whether each sample is more than the tolerance has to notice.
    live: Vec<bool>,
    /// The least delay over the band, in units of `1/ω₀`.
    delay: f64,
}

impl Line {
    fn new(samples: &LineSamples<'_>) -> Result<Self, FitError> {
        let x = sample_points();
        let whole = [samples.reflection, samples.loss, samples.phase];
        if whole.iter().any(|values| values.len() != x.len())
            || whole
                .iter()
                .any(|values| values.iter().any(|v| !v.is_finite()))
        {
            return Err(FitError::Shape(
                "the line's formulas do not give a number at every frequency".into(),
            ));
        }
        let propagation: Vec<Complex64> = samples
            .loss
            .iter()
            .zip(samples.phase)
            .map(|(&loss, &phase)| Complex64::from_polar((-loss).exp(), -phase))
            .collect();
        let live = x
            .iter()
            .zip(&propagation)
            .map(|(&x, h)| h.norm() > 2.0 * tolerance(x))
            .collect();
        let delay = x
            .iter()
            .zip(samples.phase)
            .map(|(x, phase)| phase / x)
            .fold(f64::INFINITY, f64::min);
        Ok(Self {
            x,
            reflection: samples.reflection.to_vec(),
            phase: samples.phase.to_vec(),
            propagation,
            live,
            delay,
        })
    }

    /// The model of a line that is a delay and nothing else, exactly.
    fn pure_delay(&self) -> Option<LineModel> {
        let turn = *self.phase.last()?;
        let exact = turn > 2.0
            && self.reflection.iter().all(|g| g.abs() < 1e-9)
            && self
                .x
                .iter()
                .zip(&self.propagation)
                .all(|(x, h)| (h - Complex64::from_polar(1.0, -x * self.delay)).norm() < 1e-9);
        exact.then(|| LineModel {
            reflection: Filter::default(),
            through: Filter {
                d: 1.0,
                ..Filter::default()
            },
            delay: self.delay,
            report: LineReport {
                near: 0.0,
                across: 0.0,
                band: 1.0,
                largest_error: 0.0,
            },
        })
    }

    /// The phase error aimed for in the propagation factor at sample `i`, as
    /// a value: the tolerance, or three times the line's phase of it where
    /// that is less, and a thousandth of the phase.
    fn phase_tolerance(&self, i: usize) -> f64 {
        let phase = self.phase[i];
        tolerance(self.x[i]) * (3.0 * phase).min(1.0)
            + 0.001 * phase.min(30.0) * self.propagation[i].norm()
    }

    /// The best passive model with `order` poles in its propagation factor
    /// and one of `reflections` at its ends.
    fn model(
        &self,
        order: usize,
        reflections: &[Filter],
        abort: &dyn AbortSignal,
    ) -> Result<Option<LineModel>, FitError> {
        let capacity = PHASE_PER_POLE * order as f64;
        // The band these poles can follow: where the phase a common delay
        // leaves is no more than most of what they turn.
        let left = |i: usize| self.phase[i] - self.x[i] * self.delay;
        let followed = (0..self.x.len())
            .take_while(|&i| !self.live[i] || left(i) <= 0.6 * capacity)
            .count()
            .max(2);
        let band = if followed == self.x.len() {
            1.0
        } else {
            self.x[followed - 1]
        };
        let top = (0..followed)
            .rev()
            .find(|&i| self.live[i])
            .unwrap_or(followed - 1);
        let most_left = (0..followed)
            .filter(|&i| self.live[i])
            .map(left)
            .fold(0.0, f64::max);
        // What the poles can turn beyond that is delay given back to them.
        let mut delay = self.delay - (capacity - most_left).max(0.0) / self.x[top];
        if delay < 0.15 * self.delay {
            delay = 0.0;
        }
        let nothing = Complex64::new(0.0, 0.0);
        // Past the band a very short line goes on as it is, as far as its
        // poles reach, and any other is let die out.
        let turn = *self.phase.last().unwrap_or(&0.0) - delay;
        let last = self.propagation.last().map_or(0.0, |h| h.norm());
        let past = |x: f64| {
            if band >= 1.0 && turn < 1.0 && turn * x <= 0.6 * capacity {
                Complex64::from_polar(last, -turn * x)
            } else {
                nothing
            }
        };
        let mut target = Target::new(1.0);
        for (i, &x) in self.x.iter().enumerate() {
            if i < followed {
                let turned = self.propagation[i] * Complex64::from_polar(1.0, x * delay);
                let weights = [1.0 / tolerance(x), 1.0 / self.phase_tolerance(i)];
                target.push(x, turned, weights);
            } else {
                target.push(x, nothing, [PAST_WEIGHT; 2]);
            }
        }
        for x in points_past_the_band() {
            target.push(x, past(x), [PAST_WEIGHT; 2]);
        }
        let start = self.x[top].max(2.0 / turn.max(1e-9));
        let poles = target.poles(starting_poles(order, start), abort)?;
        let grid = grid(&[&poles, &REFLECTION_POLES]);
        let through = Bounded::new(&target, &poles, &grid, abort)?;
        let model = |reflection: &Filter, rounds: usize| -> Result<Option<LineModel>, FitError> {
            let discs = |x: f64| passive_discs(reflection.at(x), x * delay);
            let Some(filter) = through.closest(&discs, rounds, abort)? else {
                return Ok(None);
            };
            let mut model = LineModel {
                reflection: reflection.clone(),
                through: filter,
                delay,
                report: LineReport {
                    near: 0.0,
                    across: 0.0,
                    band,
                    largest_error: 0.0,
                },
            };
            model.report = self.report(&model, followed);
            Ok(Some(model))
        };
        // The reflection that does best at first is the one worth the search
        // for the least largest error.
        let mut best: Option<LineModel> = None;
        for reflection in reflections {
            let own = self.reflection_error(reflection, followed);
            if best.as_ref().is_some_and(|best| own >= best.report.worst()) {
                continue;
            }
            if let Some(model) = model(reflection, 0)?
                && best
                    .as_ref()
                    .is_none_or(|best| model.report.worst() < best.report.worst())
            {
                best = Some(model);
            }
        }
        let Some(first) = best else {
            return Ok(None);
        };
        if first.report.worst() <= 1.0 {
            return Ok(Some(first));
        }
        const ROUNDS: usize = 3;
        let last = model(&first.reflection, ROUNDS)?;
        Ok(last
            .filter(|last| last.report.worst() < first.report.worst())
            .or(Some(first)))
    }

    /// The largest error, as a multiple of the tolerance, of the line's own
    /// reflection with an end's reflection modelled by `reflection` and
    /// nothing else.
    fn reflection_error(&self, reflection: &Filter, followed: usize) -> f64 {
        let error = |i: usize| {
            let (x, h) = (self.x[i], self.propagation[i]);
            let exact = scattering(Complex64::new(self.reflection[i], 0.0), h);
            (exact.0 - scattering(reflection.at(x), h).0).norm() / tolerance(x)
        };
        (0..followed).map(error).fold(0.0, f64::max)
    }

    /// The reflections worth trying, the simplest first.
    fn reflections(&self, abort: &dyn AbortSignal) -> Result<Vec<Filter>, FitError> {
        let mut reflections = vec![Filter::default()];
        if self.reflection.iter().any(|g| g.abs() > 1e-9) {
            for bound in REFLECTION_BOUNDS {
                reflections.extend(self.reflection_within(bound, abort)?);
            }
        }
        Ok(reflections)
    }

    /// The reflection at an end, no larger than `bound` anywhere.
    fn reflection_within(
        &self,
        bound: f64,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Filter>, FitError> {
        let mut target = Target::new(0.0);
        for (i, &x) in self.x.iter().enumerate() {
            let h = self.propagation[i];
            // A short line's reflections from its two ends nearly cancel.
            let shown = (1.0 - h * h).norm().clamp(0.02, 1.0) / tolerance(x);
            // Its imaginary part costs the propagation factor twice.
            let value = Complex64::new(self.reflection[i], 0.0);
            target.push(x, value, [shown, 1.5 * shown]);
        }
        let grid = grid(&[&REFLECTION_POLES]);
        let discs = |_: f64| [Disc::around_zero(bound, 0.0); 2];
        const ROUNDS: usize = 3;
        Bounded::new(&target, &REFLECTION_POLES, &grid, abort)?.closest(&discs, ROUNDS, abort)
    }

    /// How close `model` comes over the samples it follows.
    fn report(&self, model: &LineModel, followed: usize) -> LineReport {
        let mut report = model.report;
        for i in 0..followed {
            let x = self.x[i];
            let exact = scattering(Complex64::new(self.reflection[i], 0.0), self.propagation[i]);
            let fitted = scattering(model.reflection.at(x), model.propagation(x));
            let near = (exact.0 - fitted.0).norm();
            let across = exact.1 - fitted.1;
            let turned = across * exact.1.conj() / exact.1.norm().max(f64::MIN_POSITIVE);
            report.largest_error = report.largest_error.max(near).max(across.norm());
            report.near = report.near.max(near / tolerance(x));
            report.across = report
                .across
                .max(turned.re.abs() / tolerance(x))
                .max(turned.im.abs() / self.phase_tolerance(i));
        }
        report
    }
}

/// `S11` and `S21` of a line of end reflection `g` and propagation factor
/// `h`, referred to `R`.
pub fn scattering(g: Complex64, h: Complex64) -> (Complex64, Complex64) {
    let around = 1.0 - g * g * h * h;
    (g * (1.0 - h * h) / around, h * (1.0 - g * g) / around)
}

/// Fit the reflection of a one-port, 1 at DC and never more, given at
/// [`sample_points`]. The second result is the largest error at a sample.
pub fn fit_reflection(
    values: &[Complex64],
    abort: &dyn AbortSignal,
) -> Result<(Filter, f64), FitError> {
    let x = sample_points();
    if values.len() != x.len()
        || values
            .iter()
            .any(|v| !(v.re.is_finite() && v.im.is_finite()))
    {
        return Err(FitError::Shape(
            "the reflection is not a number at every frequency".into(),
        ));
    }
    let mut target = Target::new(1.0);
    for (&x, &value) in x.iter().zip(values) {
        target.push(x, value, [1.0 / tolerance(x); 2]);
    }
    let mut best: Option<(Filter, f64, f64)> = None;
    for order in [1, 2, 3, 4, 6] {
        let poles = target.poles(starting_poles(order, 1.0), abort)?;
        let grid = grid(&[&poles]);
        let discs = |_: f64| [Disc::around_zero(1.0, 1.0); 2];
        let bounded = Bounded::new(&target, &poles, &grid, abort)?;
        let Some(filter) = bounded.closest(&discs, 3, abort)? else {
            continue;
        };
        let (mut worst, mut largest) = (0.0_f64, 0.0_f64);
        for (&x, value) in x.iter().zip(values) {
            let error = (filter.at(x) - value).norm();
            largest = largest.max(error);
            worst = worst.max(error / tolerance(x));
        }
        if best.as_ref().is_some_and(|best| worst > 0.75 * best.2) {
            break;
        }
        best = Some((filter, largest, worst));
        if worst <= 1.0 {
            break;
        }
    }
    best.map(|(filter, largest, _)| (filter, largest))
        .ok_or_else(|| FitError::Shape("no passive model of the reflection was found".into()))
}

/// Poles to start from for a response that lives up to `top`: a few real ones
/// spread by ratio, for losses that go as a root of the frequency, and pairs
/// spread evenly.
fn starting_poles(order: usize, top: f64) -> Vec<Pole> {
    match order {
        0 | 1 => return vec![Pole::Real(-top); order],
        2 => return vec![Pole::Pair(Complex64::new(-0.7, 1.2) * top)],
        3 => {
            return vec![
                Pole::Real(-0.5 * top),
                Pole::Pair(Complex64::new(-0.6, 1.3) * top),
            ];
        }
        _ => {}
    }
    let mut real = if order < 8 {
        0
    } else {
        (order / 4).clamp(2, 6)
    };
    real += (order - real) % 2;
    let pairs = (order - real) / 2;
    let along = |i: usize, count: usize| i as f64 / (count.max(2) - 1) as f64;
    let mut poles: Vec<Pole> = (0..real)
        .map(|i| Pole::Real(-2e-3 * 250.0_f64.powf(along(i, real)) * top))
        .collect();
    let first = 0.8 / pairs as f64;
    poles.extend((0..pairs).map(|i| {
        let at = first + (1.1 - first) * along(i, pairs);
        Pole::Pair(Complex64::new(-0.12, at) * top)
    }));
    poles
}

/// Frequencies at which a model's limits are held: spread by ratio from far
/// below its lowest pole, where the limits are already those at DC, to far
/// above its highest, evenly through the band and past it, and around each
/// resonance.
fn grid(sets: &[&[Pole]]) -> Vec<f64> {
    let sizes = || {
        sets.iter()
            .flat_map(|set| set.iter())
            .map(|pole| pole.value().norm())
    };
    let lowest = 1e-3 * sizes().fold(1.0, f64::min);
    let highest = 100.0 * sizes().fold(1.0, f64::max);
    let ratio = (highest / lowest).ln();
    const BY_RATIO: usize = 260;
    let mut points: Vec<f64> = (0..BY_RATIO)
        .map(|i| lowest * (ratio * i as f64 / (BY_RATIO - 1) as f64).exp())
        .chain((1..240).map(|i| f64::from(i) * 0.0105))
        .chain([10.0, 100.0, 1e4].map(|by| by * highest))
        .collect();
    for pole in sets.iter().flat_map(|set| set.iter()) {
        if let Pole::Pair(a) = pole {
            let width = a.re.abs();
            points.extend(
                [-3.0, -1.5, -0.7, -0.3, 0.0, 0.3, 0.7, 1.5, 3.0]
                    .into_iter()
                    .map(|at| a.im + at * width)
                    .filter(|&x| x > lowest),
            );
        }
    }
    points.sort_by(f64::total_cmp);
    points.dedup_by(|a, b| (*a - *b).abs() <= 1e-9 * *b);
    points
}

/// Where a value has to lie.
#[derive(Debug, Clone, Copy)]
struct Disc {
    centre: Complex64,
    radius: f64,
    /// The square of the DC value's distance from the centre over that of
    /// the radius, given as it is known: near DC a value on the rim is told
    /// from one just over it only by what differs from DC.
    dc_over: f64,
}

impl Disc {
    /// The disc around zero, for a filter that is `dc` at DC.
    fn around_zero(radius: f64, dc: f64) -> Self {
        Self {
            centre: Complex64::new(0.0, 0.0),
            radius,
            dc_over: (dc - radius) * (dc + radius),
        }
    }

    /// How far the value `dc + away` is outside.
    fn over(&self, dc: f64, away: Complex64) -> f64 {
        let square = 2.0 * dc * away.re + away.norm_sqr()
            - 2.0 * ((dc + away) * self.centre.conj()).re
            + self.dc_over;
        square / ((dc + away - self.centre).norm() + self.radius)
    }
}

/// The two discs that keep a line passive where its reflection is `g`, for a
/// propagation factor whose delay, taken out of it, turns by `turn`. Where
/// the delay turns far, a disc inside both for every turn stands for them,
/// reached through smaller ones inside each.
fn passive_discs(g: Complex64, turn: f64) -> [Disc; 2] {
    let k = 4.0 * g.im.abs() / (1.0 - g.norm_sqr()).max(1e-12);
    let inward = 0.5 * k * (2.0 * turn - 1.0).clamp(0.0, 1.0);
    let whole = (1.0 + 0.25 * k * k).sqrt();
    let radius = whole - inward;
    let centre = Complex64::new(-turn.sin(), turn.cos()) * (0.5 * k - inward);
    let dc_over = 2.0 * inward * (whole - 0.5 * k);
    [centre, -centre].map(|centre| Disc {
        centre,
        radius,
        dc_over,
    })
}

/// Samples to be followed by a filter whose DC value is given.
struct Target {
    x: Vec<f64>,
    values: Vec<Complex64>,
    /// Each sample's weights: of an error along its value, which changes its
    /// size, and of one across it, which turns it.
    weights: Vec<[f64; 2]>,
    dc: f64,
}

impl Target {
    fn new(dc: f64) -> Self {
        Self {
            x: Vec::new(),
            values: Vec::new(),
            weights: Vec::new(),
            dc,
        }
    }

    fn push(&mut self, x: f64, value: Complex64, weights: [f64; 2]) {
        self.x.push(x);
        self.values.push(value);
        self.weights.push(weights);
    }

    /// The unit value an error at sample `i` is measured along, conjugated.
    fn along(&self, i: usize) -> Complex64 {
        let size = self.values[i].norm();
        if size > 0.0 {
            self.values[i].conj() / size
        } else {
            Complex64::new(1.0, 0.0)
        }
    }

    /// Relocate `poles` to where these samples want them, as
    /// `Problem::relocate` does for a matrix, with the DC value held.
    fn poles(&self, mut poles: Vec<Pole>, abort: &dyn AbortSignal) -> Result<Vec<Pole>, FitError> {
        const ROUNDS: usize = 6;
        for _ in 0..ROUNDS {
            let next = self.relocated(&poles, abort)?;
            let settled = super::pole_change(&poles, &next) < 0.01;
            poles = next;
            if settled {
                break;
            }
        }
        Ok(poles)
    }

    fn relocated(&self, poles: &[Pole], abort: &dyn AbortSignal) -> Result<Vec<Pole>, FitError> {
        let order = basis::order(poles);
        let count = self.x.len();
        let rows = rows_from_dc(poles, &self.x);
        let at_dc = values_at_dc(poles);
        // σ·h = Σ c·φ + d with σ = Σ c̃·φ + d̃, and both sides equal at DC.
        let mut a = Matrix::zeros(2 * count, 2 * order + 1);
        let (mut energy, mut sums) = (0.0, vec![0.0; order]);
        for i in 0..count {
            let [size, turn] = self.weights[i];
            let along = self.along(i);
            let mut put = |column: usize, value: Complex64| {
                let value = value * along;
                a.set(i, column, size * value.re);
                a.set(count + i, column, turn * value.im);
            };
            let away = self.values[i] - self.dc;
            for n in 0..order {
                let phi = rows[i * order + n];
                put(n, phi);
                // h·φ - dc·φ(0) = h·(φ - φ(0)) + (h - dc)·φ(0).
                put(order + n, -(self.values[i] * phi + away * at_dc[n]));
                sums[n] += phi.re + at_dc[n];
            }
            put(2 * order, -away);
            energy += self.values[i].norm_sqr() * size * size;
        }
        dense::householder(&mut a, None, abort)?;
        let width = order + 1;
        let mut stacked = Matrix::zeros(width + 1, width);
        for r in 0..width {
            for c in r..width {
                stacked.set(r, c, a.at(order + r, order + c));
            }
        }
        let scale = energy.sqrt() / count as f64;
        for (n, sum) in sums.iter().enumerate() {
            stacked.set(width, n, scale * sum);
        }
        stacked.set(width, order, scale * count as f64);
        let mut rhs = Matrix::zeros(width + 1, 1);
        rhs.set(width, 0, scale * count as f64);
        let solution = dense::least_squares(stacked, rhs, abort)?;
        let d = solution.at(order, 0);
        let d = d.abs().clamp(1e-8, 1e8).copysign(d);
        let (mut state, input) = basis::realisation(poles);
        for (row, b) in state.iter_mut().zip(&input) {
            for (n, value) in row.iter_mut().enumerate() {
                *value -= b * solution.at(n, 0) / d;
            }
        }
        Ok(basis::poles_from_eigenvalues(&eigenvalues(&state, abort)?)
            .into_iter()
            .map(|pole| damped(pole.stabilized()))
            .collect())
    }
}

/// A pole no closer to the axis than a two-hundredth of its size: nothing in
/// a line rings longer.
fn damped(pole: Pole) -> Pole {
    match pole {
        Pole::Real(a) => Pole::Real(a.min(-1e-7)),
        Pole::Pair(a) => Pole::Pair(Complex64::new(a.re.min(-0.005 * a.im), a.im)),
    }
}

/// The basis of `poles` less its value at DC, by rows of `x`.
fn rows_from_dc(poles: &[Pole], x: &[f64]) -> Vec<Complex64> {
    let mut rows = Vec::with_capacity(x.len() * basis::order(poles));
    let mut row = Vec::with_capacity(basis::order(poles));
    for &x in x {
        basis::evaluate_from_dc(poles, Complex64::new(0.0, x), &mut row);
        rows.append(&mut row);
    }
    rows
}

/// The basis of `poles` at DC, which is real.
fn values_at_dc(poles: &[Pole]) -> Vec<f64> {
    let mut row = Vec::new();
    basis::evaluate(poles, Complex64::new(0.0, 0.0), &mut row);
    row.into_iter().map(|phi| phi.re).collect()
}

/// The search for the residues, poles given, that follow a target most
/// closely while the filter stays inside a disc or two at every frequency.
///
/// Least squares gives the residues without the limits. A limit in which the
/// filter lies outside is then taken as the half plane that touches its disc
/// where the filter is nearest it, the residues are moved to the nearest that
/// keep every half plane taken so far (Goldfarb and Idnani's dual method),
/// and so on until no limit is exceeded. The weights are then raised where
/// the error is largest (Lawson), so that the largest error is what is made
/// small, and the search is run again.
struct Bounded<'a> {
    target: &'a Target,
    poles: &'a [Pole],
    order: usize,
    grid: &'a [f64],
    /// The basis less its value at DC at the samples and at the grid.
    rows: Vec<Complex64>,
    grid_rows: Vec<Complex64>,
}

/// A half plane `g·c ≥ h` the coefficients are kept in.
struct Cut {
    g: Vec<f64>,
    h: f64,
}

/// Where a value has to lie at every frequency.
type Limits<'a> = &'a dyn Fn(f64) -> [Disc; 2];

impl<'a> Bounded<'a> {
    fn new(
        target: &'a Target,
        poles: &'a [Pole],
        grid: &'a [f64],
        abort: &dyn AbortSignal,
    ) -> Result<Self, FitError> {
        poll(abort)?;
        Ok(Self {
            target,
            poles,
            order: basis::order(poles),
            grid,
            rows: rows_from_dc(poles, &target.x),
            grid_rows: rows_from_dc(poles, grid),
        })
    }

    /// The share of the margin asked at `x`: near DC a filter that is 1 there
    /// can be under 1 by no more than the frequency squared.
    fn share(&self, x: f64) -> f64 {
        if self.target.dc.abs() < 1.0 {
            1.0
        } else {
            x * x / (1.0 + x * x)
        }
    }

    /// The closest filter within `limits` at every frequency, after `rounds`
    /// of raising the weights, or `None` when none is.
    fn closest(
        &self,
        limits: Limits<'_>,
        rounds: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Filter>, FitError> {
        let on_grid: Vec<[Disc; 2]> = self.grid.iter().map(|&x| limits(x)).collect();
        let given = &self.target.weights;
        let size = |weights: &[[f64; 2]]| {
            weights
                .iter()
                .map(|w| w[0] * w[0] + w[1] * w[1])
                .sum::<f64>()
                .sqrt()
        };
        let mut weights = given.clone();
        let mut cuts: Vec<Cut> = Vec::new();
        let mut best: Option<(f64, Vec<f64>)> = None;
        for round in 0..=rounds {
            let Some(c) = self.within(&weights, (limits, &on_grid), &mut cuts, abort)? else {
                break;
            };
            let errors: Vec<f64> = (0..given.len())
                .map(|i| {
                    let value = self.target.dc + value(&self.rows, self.order, i, &c);
                    let error = (value - self.target.values[i]) * self.target.along(i);
                    (error.re * given[i][0])
                        .abs()
                        .max((error.im * given[i][1]).abs())
                })
                .collect();
            let worst = errors.iter().copied().fold(0.0, f64::max);
            if best.as_ref().is_none_or(|best| worst < best.0) {
                best = Some((worst, c));
            }
            if worst < 0.5 {
                break;
            }
            if round < rounds {
                for (weight, error) in weights.iter_mut().zip(&errors) {
                    let raise = (error / worst).max(0.05).sqrt();
                    *weight = weight.map(|w| w * raise);
                }
                let scale = size(given) / size(&weights);
                for weight in &mut weights {
                    *weight = weight.map(|w| w * scale);
                }
            }
        }
        let at_dc = values_at_dc(self.poles);
        Ok(best.map(|(_, c)| Filter {
            d: self.target.dc - dot(&at_dc, &c),
            poles: self.poles.to_vec(),
            c,
        }))
    }

    /// The least-squares coefficients within `limits`, whose second part is
    /// their values on the grid, under `weights`, with the half planes that
    /// took added to `cuts`.
    fn within(
        &self,
        weights: &[[f64; 2]],
        limits: (Limits<'_>, &[[Disc; 2]]),
        cuts: &mut Vec<Cut>,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<f64>>, FitError> {
        let (n, count) = (self.order, self.target.x.len());
        let mut a = Matrix::zeros(2 * count + n, n);
        let mut b = Matrix::zeros(2 * count + n, 1);
        for (i, [size, turn]) in weights.iter().enumerate() {
            let along = self.target.along(i);
            for k in 0..n {
                let phi = self.rows[i * n + k] * along;
                a.set(i, k, size * phi.re);
                a.set(count + i, k, turn * phi.im);
            }
            let away = (self.target.values[i] - self.target.dc) * along;
            b.set(i, 0, size * away.re);
            b.set(count + i, 0, turn * away.im);
        }
        for k in 0..n {
            let size = norm(a.column(k)).max(f64::MIN_POSITIVE);
            a.set(2 * count + k, k, super::RESIDUE_DAMPING * size);
        }
        dense::householder(&mut a, Some(&mut b), abort)?;
        // In y = R·c the distance to the least-squares answer is |y - y₀|.
        let mut nearest = Nearest::new((0..n).map(|k| b.at(k, 0)).collect());
        let to_y = |g: &[f64]| -> Vec<f64> {
            let mut z = vec![0.0; n];
            for k in 0..n {
                let sum: f64 = (0..k).map(|j| a.at(j, k) * z[j]).sum();
                z[k] = (g[k] - sum) / a.at(k, k);
            }
            z
        };
        let to_c = |y: &[f64]| -> Vec<f64> {
            let mut c = vec![0.0; n];
            for k in (0..n).rev() {
                let sum: f64 = (k + 1..n).map(|j| a.at(k, j) * c[j]).sum();
                c[k] = (y[k] - sum) / a.at(k, k);
            }
            c
        };
        for cut in cuts.iter() {
            if !nearest.keep(to_y(&cut.g), cut.h) {
                return Ok(None);
            }
        }
        const ROUNDS: usize = 60;
        for _ in 0..ROUNDS {
            poll(abort)?;
            let c = to_c(&nearest.y);
            let exceeded = self.exceeded_limits(&c, limits);
            if exceeded.is_empty() {
                return Ok(Some(c));
            }
            for cut in exceeded {
                if !nearest.keep(to_y(&cut.g), cut.h) {
                    return Ok(None);
                }
                cuts.push(cut);
            }
        }
        Ok(None)
    }

    /// How far a value `away` from DC's is over the limit `disc` at `x`, as a
    /// share of the margin's; half the margin over it is not over it.
    fn over(&self, x: f64, disc: Disc, away: Complex64) -> f64 {
        disc.over(self.target.dc, away) / self.share(x) + 0.5 * MARGIN
    }

    /// The half plane of each limit where the filter exceeds it the most. The
    /// grid finds each place where it comes near a limit, and a search
    /// between the grid's points how near.
    fn exceeded_limits(&self, c: &[f64], limits: (Limits<'_>, &[[Disc; 2]])) -> Vec<Cut> {
        const STEPS: usize = 16;
        let (limits, on_grid) = limits;
        let count = self.grid.len();
        let mut row = Vec::with_capacity(self.order);
        let mut cuts = Vec::new();
        let values: Vec<Complex64> = (0..count)
            .map(|i| value(&self.grid_rows, self.order, i, c))
            .collect();
        for side in [0, 1] {
            let over: Vec<f64> = (0..count)
                .map(|i| self.over(self.grid[i], on_grid[i][side], values[i]))
                .collect();
            for i in 0..count {
                let (before, after) = (i.saturating_sub(1), (i + 1).min(count - 1));
                let bend = 2.0 * over[i] - over[before] - over[after];
                // Between grid points a parabola rises an eighth of its bend.
                if over[i] < over[before] || over[i] < over[after] || over[i] < -0.5 * bend {
                    continue;
                }
                let mut peak = (over[i], self.grid[i]);
                let (mut low, mut high) = (self.grid[before], self.grid[after]);
                for _ in 0..STEPS {
                    let third = (high - low) / 3.0;
                    let [left, right] = [low + third, high - third].map(|x| {
                        let away = self.away_from_dc(x, c, &mut row);
                        self.over(x, limits(x)[side], away)
                    });
                    if left > right {
                        if left > peak.0 {
                            peak = (left, low + third);
                        }
                        high -= third;
                    } else {
                        if right > peak.0 {
                            peak = (right, high - third);
                        }
                        low += third;
                    }
                }
                if peak.0 <= 0.0 {
                    continue;
                }
                let x = peak.1;
                let disc = limits(x)[side];
                let share = self.share(x);
                let away = self.away_from_dc(x, c, &mut row);
                let outward = self.target.dc + away - disc.centre;
                let toward = outward.conj() / outward.norm();
                let over = disc.over(self.target.dc, away) - (toward * away).re;
                cuts.push(Cut {
                    g: row.iter().map(|phi| -(toward * phi).re / share).collect(),
                    h: over / share + MARGIN,
                });
            }
        }
        cuts
    }

    /// How far the filter of coefficients `c` is at `x` from its value at DC,
    /// leaving the basis there in `row`.
    fn away_from_dc(&self, x: f64, c: &[f64], row: &mut Vec<Complex64>) -> Complex64 {
        basis::evaluate_from_dc(self.poles, Complex64::new(0.0, x), row);
        value(row, self.order, 0, c)
    }
}

fn norm(values: &[f64]) -> f64 {
    dot(values, values).sqrt()
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// `Σ c_n·row_n` for row `i` of `rows`.
fn value(rows: &[Complex64], order: usize, i: usize, c: &[f64]) -> Complex64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (phi, c) in rows[i * order..(i + 1) * order].iter().zip(c) {
        re += phi.re * c;
        im += phi.im * c;
    }
    Complex64::new(re, im)
}

/// The point nearest a given one among those in every half plane kept so
/// far, by Goldfarb and Idnani's dual method: the half planes that hold it
/// where it is, each with the force it holds it with. Their normals are
/// `Q·R`, `Q` square and orthonormal, updated by plane rotations as half
/// planes are taken in and let go.
struct Nearest {
    y: Vec<f64>,
    forces: Vec<f64>,
    /// The columns of `Q`.
    q: Vec<Vec<f64>>,
    /// The columns of `R`, one for each force.
    r: Vec<Vec<f64>>,
}

impl Nearest {
    fn new(start: Vec<f64>) -> Self {
        let n = start.len();
        let unit = |k: usize| (0..n).map(|i| f64::from(u8::from(i == k))).collect();
        Self {
            y: start,
            forces: Vec::new(),
            q: (0..n).map(unit).collect(),
            r: Vec::new(),
        }
    }

    /// Move to the nearest point that is also in `g·y ≥ h`; `false` when
    /// there is none.
    fn keep(&mut self, mut g: Vec<f64>, mut h: f64) -> bool {
        // Half the margin is not asked for, so a part of it is not short.
        let slack = 0.1 * MARGIN / norm(&g).max(f64::MIN_POSITIVE);
        let size = norm(&g);
        if size == 0.0 {
            return h <= 0.0;
        }
        g.iter_mut().for_each(|v| *v /= size);
        h /= size;
        let mut force = 0.0;
        // Each turn takes the half plane in or lets one go.
        for _ in 0..200 {
            let short = h - dot(&g, &self.y);
            if short <= slack && force == 0.0 {
                return true;
            }
            let held = self.forces.len();
            let along: Vec<f64> = self.q.iter().map(|q| dot(q, &g)).collect();
            let square = dot(&along[held..], &along[held..]);
            // The share of each half plane that holds in the new one.
            let mut shares = along[..held].to_vec();
            for k in (0..held).rev() {
                shares[k] /= self.r[k][k];
                let share = shares[k];
                for (value, r) in shares[..k].iter_mut().zip(&self.r[k]) {
                    *value -= share * r;
                }
            }
            // How far the forces of those holding now let it go.
            let release = shares
                .iter()
                .enumerate()
                .filter(|(_, share)| **share > 0.0)
                .map(|(k, share)| (k, self.forces[k] / share))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let full = if square > 1e-14 {
                short.max(0.0) / square
            } else {
                f64::INFINITY
            };
            let step = release.map_or(full, |(_, at)| at.min(full));
            if step.is_infinite() {
                return false;
            }
            if full.is_finite() {
                for (q, part) in self.q[held..].iter().zip(&along[held..]) {
                    for (y, q) in self.y.iter_mut().zip(q) {
                        *y += step * part * q;
                    }
                }
            }
            for (force, share) in self.forces.iter_mut().zip(&shares) {
                *force -= step * share;
            }
            force += step;
            match release {
                Some((k, at)) if at < full => self.let_go(k),
                _ => {
                    self.take_in(along, force);
                    return true;
                }
            }
        }
        false
    }

    /// Take in the half plane whose normal is `along` in `Q`'s columns.
    fn take_in(&mut self, mut along: Vec<f64>, force: f64) {
        let held = self.forces.len();
        for k in (held + 1..along.len()).rev() {
            let turn = Turn::onto(along[k - 1], along[k]);
            (along[k - 1], along[k]) = turn.of(along[k - 1], along[k]);
            self.turn_columns(k - 1, turn);
        }
        along.truncate(held + 1);
        self.r.push(along);
        self.forces.push(force);
    }

    /// Let go of the half plane `k`.
    fn let_go(&mut self, k: usize) {
        self.r.remove(k);
        self.forces.remove(k);
        for at in k..self.r.len() {
            let turn = Turn::onto(self.r[at][at], self.r[at][at + 1]);
            for column in &mut self.r[at..] {
                (column[at], column[at + 1]) = turn.of(column[at], column[at + 1]);
            }
            self.r[at].truncate(at + 1);
            self.turn_columns(at, turn);
        }
    }

    /// Turn columns `k` and `k + 1` of `Q`.
    fn turn_columns(&mut self, k: usize, turn: Turn) {
        let (before, after) = self.q.split_at_mut(k + 1);
        for (a, b) in before[k].iter_mut().zip(&mut after[0]) {
            (*a, *b) = turn.of(*a, *b);
        }
    }
}

/// A plane rotation.
#[derive(Clone, Copy)]
struct Turn {
    cos: f64,
    sin: f64,
}

impl Turn {
    /// The one that takes `(a, b)` to `(|(a, b)|, 0)`.
    fn onto(a: f64, b: f64) -> Self {
        let size = a.hypot(b);
        if size == 0.0 {
            return Self { cos: 1.0, sin: 0.0 };
        }
        Self {
            cos: a / size,
            sin: b / size,
        }
    }

    fn of(self, a: f64, b: f64) -> (f64, f64) {
        (self.cos * a + self.sin * b, self.cos * b - self.sin * a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::NoAbort;

    /// A line of impedance `r·(1 + rise·x²/(1 + x²))` with skin loss, `turn`
    /// radians long at the band's top: rising impedance and loss without the
    /// phase that goes with them, which no causal line has.
    fn samples(rise: f64, loss: f64, turn: f64) -> [Vec<f64>; 3] {
        let x = sample_points();
        let of = |value: &dyn Fn(f64) -> f64| x.iter().map(|&x| value(x)).collect();
        [
            of(&|x| {
                let z = 1.0 + rise * x * x / (1.0 + x * x);
                (z - 1.0) / (z + 1.0)
            }),
            of(&|x| loss * x.sqrt()),
            of(&|x| turn * x * (1.0 + 0.1 * x * x / (1.0 + x * x))),
        ]
    }

    fn fitted(samples: &[Vec<f64>; 3]) -> LineModel {
        let [reflection, loss, phase] = samples;
        let samples = LineSamples {
            reflection,
            loss,
            phase,
        };
        fit_line(&samples, &NoAbort).unwrap()
    }

    /// The largest gain of `model` over 1, seen from both ends alike and
    /// opposed, far finer than the fit looks.
    fn gain(model: &LineModel) -> f64 {
        (0..30_000)
            .map(|i| 1e-6 * 1e10_f64.powf(f64::from(i) / 29_999.0))
            .flat_map(|x| {
                let (g, h) = (model.reflection.at(x), model.propagation(x));
                [(g + h) / (1.0 + g * h), (g - h) / (1.0 - g * h)]
            })
            .map(|s| s.norm() - 1.0)
            .fold(f64::NEG_INFINITY, f64::max)
    }

    #[test]
    fn a_model_is_passive_at_every_length() {
        for (rise, loss) in [(0.0, 0.0), (0.3, 0.0), (0.3, 0.05), (-0.1, 0.3)] {
            for turn in [1e-2, 0.3, 2.0, 12.0, 60.0, 400.0] {
                let model = fitted(&samples(rise, loss * turn, turn));
                // What rounding leaves in the sums of a few dozen terms.
                assert!(
                    gain(&model) < 1e-12,
                    "{rise} {loss} {turn}: {}",
                    gain(&model)
                );
            }
        }
    }

    #[test]
    fn a_line_connects_its_ends_at_dc() {
        for turn in [0.3, 12.0, 60.0] {
            let model = fitted(&samples(0.3, 0.5, turn));
            assert!((model.propagation(0.0) - 1.0).norm() < 1e-12);
            assert!(model.reflection.at(0.0).norm() < 1e-12);
        }
    }

    #[test]
    fn a_plain_delay_is_exact() {
        let x = sample_points();
        let none = vec![0.0; x.len()];
        let model = fitted(&[none.clone(), none, x.iter().map(|x| 7.0 * x).collect()]);
        assert_eq!((model.through.order(), model.reflection.order()), (0, 0));
        assert!((model.delay - 7.0).abs() < 1e-12);
    }

    #[test]
    fn the_nearest_point_in_half_planes_is_found() {
        // In the plane: right of 1, above 1, and the sum at least 3.
        let mut nearest = Nearest::new(vec![0.0, 0.5]);
        assert!(nearest.keep(vec![1.0, 0.0], 1.0));
        assert!(nearest.keep(vec![0.0, 2.0], 2.0));
        assert_eq!(nearest.y, [1.0, 1.0]);
        assert!(nearest.keep(vec![1.0, 1.0], 3.0));
        // The nearest point of the sum's line, (1.25, 1.75), holds the others.
        assert!((nearest.y[0] - 1.25).abs() < 1e-14 && (nearest.y[1] - 1.75).abs() < 1e-14);
        assert!(!nearest.keep(vec![-1.0, -1.0], -2.0));
    }
}
