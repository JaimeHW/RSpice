//! Rational approximation of a sampled multiport response by vector fitting.
//!
//! An N-port's file gives its scattering matrix at a list of frequencies. A
//! transient run needs a model with states instead: a rational function
//! `S(s) = Σ R_n/(s - a_n) + D` with poles common to every entry, which is a
//! linear state-space system the circuit integrates as capacitors.
//!
//! The method is vector fitting with relaxation and common poles (Gustavsen
//! and Semlyen 1999; Gustavsen 2006), solved in its fast form, one QR per
//! entry (Deschrijver et al. 2008):
//!
//! - **Poles** are relocated as the zeros of a scaling function fitted with
//!   the data, starting from pairs spread across the band, and are kept
//!   stable by mirroring any that land on the right.
//! - **Residues and the constant term** are then a linear least-squares
//!   problem. When the response at DC is given, the model is made to equal it
//!   exactly, so a DC operating point and the data's DC agree.
//! - **The order** grows until every sample is within its tolerance,
//!   `relative·|S| + absolute`, or a fixed order is used. The only bound is
//!   the data's: fewer unknowns than equations.
//! - **Delay** is taken out of the entries whose phase turns with frequency
//!   when poles alone do not follow the data within the tolerance
//!   ([`delay`]), and where waves arrive apart from each other, as a long
//!   line's echoes do, out of each arrival ([`arrivals`]).
//! - **Passivity** of the model is checked by the Hamiltonian test and
//!   enforced by small residue changes when they keep the model within its
//!   tolerance of the fit ([`passivity`]).
//!
//! Frequencies are scaled by the top of the band before anything else, so
//! every pole and residue is of order one; the realisation carries the scale.

mod arrivals;
mod basis;
mod delay;
mod dense;
pub mod line;
mod passivity;
#[cfg(test)]
mod tests;

use self::arrivals::{Arrivals, Found};
use self::passivity::Standing;
use crate::abort_signal::AbortSignal;
use num_complex::Complex64;
use rspice_matrix::{HouseholderQr, SharedTeam};
use std::sync::atomic::{AtomicBool, Ordering};

pub use basis::Pole;
use dense::Matrix;

/// A sampled square response: one `ports`×`ports` matrix, stored by rows, per
/// frequency.
#[derive(Debug, Clone, Copy)]
pub struct Samples<'a> {
    pub ports: usize,
    /// Ascending frequencies, in hertz.
    pub frequencies_hz: &'a [f64],
    pub matrices: &'a [Vec<Complex64>],
    /// The real response at DC, stored by rows, which the model equals
    /// exactly; `None` leaves the model's DC to the fit.
    pub dc: Option<&'a [f64]>,
}

/// What the fit aims for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitOptions {
    /// Each sample's error is within `relative·|S| + absolute`.
    pub relative_tolerance: f64,
    pub absolute_tolerance: f64,
    /// A fixed number of poles, counting both members of a pair, instead of
    /// the smallest that meets the tolerance.
    pub order: Option<usize>,
    /// Take each entry's delay out before fitting it, when poles alone do
    /// not follow the data.
    pub extract_delay: bool,
    /// Move the poles to follow the DC value as well as the samples, and not
    /// only the residues: for one that the samples do not lead to.
    pub poles_follow_dc: bool,
    /// Make the model passive: always when the data is passive, within its
    /// tolerance, and otherwise only when the change keeps the model within
    /// its tolerance of the fit.
    pub enforce_passivity: bool,
    /// The most threads at work at once, the calling one among them. The
    /// model is the same to the last bit for any number.
    pub threads: usize,
}

impl Default for FitOptions {
    /// Spectre's `relerr` and `abserr`, the automatic order, delay
    /// extraction, poles that follow the samples alone, passivity enforced,
    /// and one thread.
    fn default() -> Self {
        Self {
            relative_tolerance: 0.01,
            absolute_tolerance: 1e-4,
            order: None,
            extract_delay: true,
            poles_follow_dc: false,
            enforce_passivity: true,
            threads: 1,
        }
    }
}

impl FitOptions {
    /// These, with `scale` times the tolerance.
    fn tighter(&self, scale: f64) -> Self {
        Self {
            relative_tolerance: self.relative_tolerance * scale,
            absolute_tolerance: self.absolute_tolerance * scale,
            ..*self
        }
    }
}

/// A fitted rational model in scaled frequency: entry `(k, j)` is
/// `Σ_m e^{-s·τ_m}·(Σ_n c_m,n·φ_n(s/ω₀) + d_m)` over its arrivals `m`, with
/// `φ_n` the real partial-fraction basis of the poles ([`Pole`]). An entry
/// has one arrival, most often without a delay, unless echoes along a line
/// reach its port apart from each other.
#[derive(Debug, Clone, PartialEq)]
pub struct RationalModel {
    pub ports: usize,
    /// ω₀, in radians per second: every frequency is divided by it before
    /// the poles see it.
    pub omega_scale: f64,
    /// The common poles, in scaled frequency.
    pub poles: Vec<Pole>,
    /// Each entry's basis coefficients, entries by rows: one for each state,
    /// for each of the entry's arrivals in turn.
    pub coefficients: Vec<Vec<f64>>,
    /// Each entry's constant terms, one for each arrival.
    pub constants: Vec<Vec<f64>>,
    /// Each entry's delays in seconds, ascending, one for each arrival.
    pub delays_s: Vec<Vec<f64>>,
}

/// The realisation of a [`RationalModel`] for one input port `j`: states
/// `x_j` with `dx_j/dt = time_scale·(A·x_j + b·u_j)`, and output
/// `y_k = Σ (c·x_j(t - τ) + d·u_j(t - τ))` over the arrivals of each entry
/// `(k, j)`.
#[derive(Debug, Clone, PartialEq)]
pub struct StateSpace {
    pub time_scale: f64,
    pub a: Vec<Vec<f64>>,
    pub b: Vec<f64>,
    /// Every entry's arrivals, entries by rows, each entry's by delay.
    pub arrivals: Vec<Arrival>,
}

/// What an entry gives a delay after its wave came in.
#[derive(Debug, Clone, PartialEq)]
pub struct Arrival {
    /// The entry, `k·ports + j`.
    pub entry: usize,
    pub delay_s: f64,
    /// The output row, as long as the states of one input port.
    pub c: Vec<f64>,
    pub d: f64,
}

impl RationalModel {
    /// The number of poles, counting both members of a pair.
    pub fn order(&self) -> usize {
        basis::order(&self.poles)
    }

    /// The model at complex frequency `s`, in radians per second, entries by
    /// rows.
    pub fn evaluate(&self, s: Complex64) -> Vec<Complex64> {
        let mut basis = Vec::new();
        basis::evaluate(&self.poles, s / self.omega_scale, &mut basis);
        (0..self.coefficients.len())
            .map(|entry| {
                self.arrivals_of(entry)
                    .map(|(tau, row, d)| {
                        let sum: Complex64 = basis.iter().zip(row).map(|(phi, c)| phi * c).sum();
                        (sum + d) * (-s * tau).exp()
                    })
                    .reduce(|sum, arrival| sum + arrival)
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Entry `entry`'s arrivals: each one's delay in seconds, coefficients and
    /// constant term.
    pub fn arrivals_of(&self, entry: usize) -> impl Iterator<Item = (f64, &[f64], f64)> {
        let order = self.order();
        let row = &self.coefficients[entry];
        self.delays_s[entry]
            .iter()
            .zip(&self.constants[entry])
            .enumerate()
            .map(move |(m, (&tau, &d))| (tau, &row[m * order..(m + 1) * order], d))
    }

    /// Whether any arrival has a delay.
    pub fn has_delay(&self) -> bool {
        self.delays_s.iter().flatten().any(|&tau| tau > 0.0)
    }

    /// The model at `frequency_hz`.
    pub fn at_frequency(&self, frequency_hz: f64) -> Vec<Complex64> {
        self.evaluate(Complex64::new(0.0, std::f64::consts::TAU * frequency_hz))
    }

    /// The model at DC, which is real.
    pub fn dc(&self) -> Vec<f64> {
        self.evaluate(Complex64::new(0.0, 0.0))
            .into_iter()
            .map(|value| value.re)
            .collect()
    }

    /// The state-space realisation.
    pub fn state_space(&self) -> StateSpace {
        let (a, b) = basis::realisation(&self.poles);
        StateSpace {
            time_scale: self.omega_scale,
            a,
            b,
            arrivals: (0..self.coefficients.len())
                .flat_map(|entry| {
                    self.arrivals_of(entry).map(move |(delay_s, c, d)| Arrival {
                        entry,
                        delay_s,
                        c: c.to_vec(),
                        d,
                    })
                })
                .collect(),
        }
    }
}

/// How the model stands against passivity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModelPassivity {
    /// No singular value of the model reaches 1 at any frequency.
    Passive,
    /// The fit was not passive, and residue changes made it so; `change`
    /// is the passive model's worst error at a sample, as a share of that
    /// sample's tolerance. It exceeds 1 only for passive data, whose model
    /// is always made passive, when no passive model the fit could find
    /// follows the data within the tolerance. The model keeps the data's DC
    /// value exactly unless `dc_change` is given: the most the model's DC
    /// response to any incident wave moved, as a share of that wave.
    Enforced { change: f64, dc_change: Option<f64> },
    /// The model is not passive: its largest singular value is
    /// `worst_singular_value` at `frequency_hz`. `kept_out` says enforcement
    /// was tried and either failed or, for data that is not passive, would
    /// have moved the model further from the fit than its tolerance, so the
    /// fit was kept.
    NotPassive {
        worst_singular_value: f64,
        frequency_hz: f64,
        kept_out: bool,
    },
}

/// What the fit achieved.
#[derive(Debug, Clone, PartialEq)]
pub struct FitReport {
    /// The number of poles, counting both members of a pair.
    pub order: usize,
    /// The largest error at a sample, as a share of that sample's tolerance:
    /// at most 1 when the fit meets it.
    pub worst_error: f64,
    pub worst_frequency_hz: f64,
    /// The entry with the worst error, `(row, column)` from zero.
    pub worst_entry: (usize, usize),
    /// The root mean square of every sample's error as a share of its
    /// tolerance.
    pub rms_error: f64,
    pub passivity: ModelPassivity,
    /// Whether a delay was taken out of any entry.
    pub delay_extracted: bool,
}

/// Why no model was made.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FitError {
    #[error("the rational fit was stopped")]
    Aborted,
    #[error("{0}")]
    Shape(String),
    /// The order grew as far as the data allows, or stopped improving,
    /// without every sample reaching its tolerance.
    #[error(
        "the rational fit reaches {:.3} times its tolerance with {} poles, worst at {} Hz in entry ({}, {})",
        .report.worst_error, .report.order, .report.worst_frequency_hz,
        .report.worst_entry.0 + 1, .report.worst_entry.1 + 1
    )]
    NotReached {
        model: Box<RationalModel>,
        report: Box<FitReport>,
    },
    #[error("the rational fit found no poles: {0}")]
    Eigen(String),
}

/// The largest singular value of the `n`×`n` complex `matrix`, stored by
/// rows.
pub fn largest_singular_value(matrix: &[Complex64], n: usize) -> f64 {
    dense::top_singular(matrix, n).value
}

/// The largest singular value a passive network's data may show at a point:
/// 1, and over it what a relative error of `relative_tolerance` in a unit
/// response can add. Data above it has gain.
pub fn passive_limit(relative_tolerance: f64) -> f64 {
    1.0 + relative_tolerance
}

/// `matrix` (`n`×`n`, by rows) with every singular value above `limit`
/// brought down to `limit`, its singular vectors kept: the nearest matrix
/// whose gain nowhere exceeds `limit`.
pub fn clip_singular_values(matrix: &[Complex64], n: usize, limit: f64) -> Vec<Complex64> {
    let mut clipped = matrix.to_vec();
    for _ in 0..n {
        let top = dense::top_singular(&clipped, n);
        if top.value <= limit * (1.0 + 1e-12) {
            break;
        }
        // Each step lowers one singular value to the limit and leaves the
        // others, so n steps reach every one above it.
        let excess = top.value - limit;
        for (i, row) in clipped.chunks_mut(n).enumerate() {
            for (j, value) in row.iter_mut().enumerate() {
                *value -= excess * top.left[i] * top.right[j].conj();
            }
        }
    }
    clipped
}

/// How strongly the residues are asked to be small, against columns of
/// unit length: enough that a direction the data barely determines gets a
/// small residue rather than two large ones that cancel in the band and gain
/// outside it, too little to move a fit the data does determine.
const RESIDUE_DAMPING: f64 = 1e-8;

/// The most numbers of factored numerators kept from the residues of a set of
/// poles to the poles' next move, a quarter of a gigabyte: room for every one
/// but of a network of many ports with many samples, whose others are factored
/// again.
const NUMERATORS_KEPT: usize = 1 << 25;

/// The least work worth waking a team of threads for, as rows times the square
/// of the columns of the matrices it factors: about four milliseconds of it.
/// The threads that help each watch half a millisecond for more before they
/// sleep, so that eight would spend longer on less by waiting than by working.
const LEAST_SHARED: u64 = 1 << 25;

/// The most poles tried, with the data's delays and without, before a search
/// for more. A line takes four or five for each turn its phase makes across
/// the band, so this many follow some fifteen turns; a search for more can
/// take minutes where this one takes seconds.
const TRIAL_ORDER: usize = 64;

/// Fit `samples` within `options`.
///
/// A fixed order that does not meet the tolerance still returns its model;
/// the report says how far off it is. A model that misses the tolerance has
/// its passivity checked and enforced as one that meets it does. Polls
/// `abort` throughout.
pub fn fit(
    samples: &Samples<'_>,
    options: &FitOptions,
    abort: &dyn AbortSignal,
) -> Result<(RationalModel, FitReport), FitError> {
    // Poles alone first. A time-domain run takes no step longer than a delay
    // in the model, however slow the circuit around it, and outside the band
    // a model with delays can gain where its network cannot; so a delay is
    // taken out only of data that a few poles do not follow without it and
    // do with it: one of each entry, or, where waves arrive apart from each
    // other, one for each arrival. Other data takes many poles either way,
    // and is given them.
    let few = Some(TRIAL_ORDER);
    let tried = |extraction| {
        let tries = Tries::default();
        attempt(samples, options, extraction, few, tries, abort)
    };
    let whole = |extraction, tries: Tries| -> Result<Attempt, FitError> {
        let tries = tries.without_limit();
        let tries = attempt(samples, options, extraction, None, tries, abort)?;
        let best = tries.best;
        Ok(best.expect("a fit without an order limit gives a model"))
    };
    let has_delay = options.extract_delay
        && Problem::new(samples, options, Extraction::One, None)?
            .delays
            .iter()
            .flatten()
            .any(|&tau| tau > 0.0);
    let serves = |outcome: &mut Attempt| outcome.serves(options);
    let mut outcome = None;
    // The fits without a delay and with one.
    let (mut plain, mut delayed) = (Tries::default(), Tries::default());
    // The best of the first, where no limit held them.
    let mut free = None;
    if has_delay {
        plain = tried(Extraction::None)?;
        outcome = plain.best.take_if(serves);
        if outcome.is_none() {
            delayed = tried(Extraction::One)?;
            outcome = delayed.best.take_if(serves);
        }
    } else if options.extract_delay && options.order.is_none() {
        plain = tried(Extraction::None)?;
        if !plain.limited {
            free = plain.best.take();
        } else if plain.best.as_ref().is_some_and(|best| best.serves(options)) {
            free = Some(whole(Extraction::None, std::mem::take(&mut plain))?);
        }
        outcome = free.take_if(serves);
    }
    if outcome.is_none() && options.extract_delay && options.order.is_none() {
        outcome = arriving(samples, options, abort)?;
    }
    let outcome = match outcome {
        Some(outcome) => outcome,
        None => {
            let mut outcome = match free {
                Some(outcome) => outcome,
                None => whole(Extraction::None, plain)?,
            };
            if has_delay && !outcome.serves(options) {
                let delayed = whole(Extraction::One, delayed)?;
                if delayed.better_than(&outcome) {
                    outcome = delayed;
                }
            }
            outcome
        }
    };
    let (model, report) = outcome.proved(samples, options, abort)?;
    if options.order.is_some() || report.worst_error <= 1.0 {
        Ok((model, report))
    } else {
        Err(FitError::NotReached {
            model: Box::new(model),
            report: Box::new(report),
        })
    }
}

/// The model whose entries are each a sum of their arrivals, when the data
/// tells them apart and a few poles then follow it: within its tolerance, or
/// down to its noise.
///
/// Two things ask for a closer look at the arrivals than the tolerance gives.
/// One it hides over the band as a whole can be over it at the ends, where the
/// fit then misses. And a line that loses little passes on no more of a wave
/// than came in only when its smaller echoes are counted too: where the model
/// is made passive only beyond the tolerance, or off the data's DC value, it
/// is fitted again at half the tolerance, as in [`attempt`], with the arrivals
/// over that.
fn arriving(
    samples: &Samples<'_>,
    options: &FitOptions,
    abort: &dyn AbortSignal,
) -> Result<Option<Attempt>, FitError> {
    let plain = Problem::new(samples, options, Extraction::None, None)?;
    let Some(mut found) = plain.arrivals(abort)? else {
        return Ok(None);
    };
    let count = |found: &[Found]| -> usize {
        let delays = found.iter().map(|entry| entry.arrivals.delays.len());
        delays.sum()
    };
    if count(&found) == found.len() {
        return Ok(None);
    }
    let mut best: Option<Attempt> = None;
    // How often the tolerance has been halved for the fit, and how often to
    // look for arrivals.
    let (mut tighter, mut deeper) = (0, 0);
    // What the last fit at this tolerance missed it by.
    let mut missed = f64::INFINITY;
    loop {
        let scale = 0.5_f64.powi(tighter);
        let fitted = options.tighter(scale);
        let all: Vec<Arrivals> = found.iter().map(|entry| entry.arrivals.clone()).collect();
        let first = match follow(samples, &fitted, &quieter(&all, scale), None, abort)? {
            Ok(first) => first,
            // Once more arrivals bring the fit no closer, it is not they that
            // are missing.
            Err(miss) => {
                if miss >= missed {
                    break;
                }
                missed = miss;
                let known = count(&found);
                while count(&found) == known {
                    deeper += 1;
                    if !found.iter().any(|entry| entry.arrivals.deeper)
                        || !plain.closer_arrivals(&mut found, 0.5_f64.powi(deeper), abort)?
                    {
                        return Ok(best.filter(|best| best.serves(options)));
                    }
                }
                continue;
            }
        };
        let poles = first.poles.clone();
        let (fewest, model) = fewest_arrivals(samples, &fitted, scale, (&all, first), abort)?;
        // Made passive, the fewest can miss what they met before.
        let pruned = fewest
            .iter()
            .zip(&all)
            .any(|(few, all)| few.delays.len() < all.delays.len());
        let every = pruned.then_some((all, poles));
        let mut settled = false;
        for (arrivals, poles) in std::iter::once((fewest, model.poles)).chain(every) {
            // A tighter fit has more room to be made passive in, so one that
            // gains more than the last is still worth it.
            let any = f64::INFINITY;
            let extraction = Extraction::Each(&arrivals, &poles);
            let limit = Some(TRIAL_ORDER);
            let asked = (&fitted, options);
            let tried = attempt_at(samples, asked, extraction, &mut None, limit, any, abort)?;
            let Tried::Model(candidate) = tried else {
                continue;
            };
            settled = true;
            if best.as_ref().is_none_or(|best| candidate.better_than(best)) {
                best = Some(*candidate);
            }
            if best
                .as_ref()
                .is_some_and(|best| best.needs_no_other(options))
            {
                return Ok(best.filter(|best| best.serves(options)));
            }
        }
        if !settled {
            break;
        }
        tighter += 1;
        missed = f64::INFINITY;
        if deeper < tighter {
            deeper = tighter;
            plain.closer_arrivals(&mut found, 0.5_f64.powi(deeper), abort)?;
        }
    }
    Ok(best.filter(|best| best.serves(options)))
}

/// The model of `arrivals` that follows `samples` within `options`, from poles
/// `near` enough or from a search for them, or what it misses the tolerance
/// by.
fn follow(
    samples: &Samples<'_>,
    options: &FitOptions,
    arrivals: &[Arrivals],
    near: Option<&[Pole]>,
    abort: &dyn AbortSignal,
) -> Result<Result<RationalModel, f64>, FitError> {
    let extraction = Extraction::Each(arrivals, &[]);
    let problem = Problem::new(samples, options, extraction, Some(TRIAL_ORDER))?;
    let fitted = match near {
        Some(poles) => problem.settle_poles(&mut poles.to_vec(), 5, abort),
        None => problem.fit_order(options, &mut None, abort),
    };
    match fitted {
        Ok((model, report)) if report.worst_error <= 1.0 => Ok(Ok(model)),
        Ok((_, report)) => Ok(Err(report.worst_error)),
        Err(FitError::NotReached { report, .. }) => Ok(Err(report.worst_error)),
        Err(error) => Err(error),
    }
}

/// The fewest of the arrivals `found` that still follow `samples` within
/// `options`, `scale` times what is asked of the model, with no more poles
/// than `model` has: a time-domain run takes no step longer than the shortest
/// delay.
fn fewest_arrivals(
    samples: &Samples<'_>,
    options: &FitOptions,
    scale: f64,
    (found, mut model): (&[Arrivals], RationalModel),
    abort: &dyn AbortSignal,
) -> Result<(Vec<Arrivals>, RationalModel), FitError> {
    let mut fewest = found.to_vec();
    // The most arrivals to take away at once.
    let mut most = usize::MAX;
    loop {
        // Every arrival after an entry's first, the least first.
        let problem = Problem::new(samples, options, Extraction::Each(&fewest, &[]), None)?;
        let mut later = problem.later_energies(&model);
        let count = later.len().div_ceil(2).min(most);
        if count == 0 {
            return Ok((fewest, model));
        }
        later.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut dropped: Vec<(usize, usize)> = later[..count]
            .iter()
            .map(|&(_, entry, m)| (entry, m))
            .collect();
        dropped.sort_unstable();
        let mut fewer = fewest.clone();
        for (entry, m) in dropped.into_iter().rev() {
            fewer[entry].delays.remove(m);
        }
        let near = Some(&model.poles[..]);
        match follow(samples, options, &quieter(&fewer, scale), near, abort)? {
            Ok(fitted) => {
                model = fitted;
                fewest = fewer;
            }
            Err(_) => most = count / 2,
        }
    }
}

/// `arrivals`, with `scale` times the noise: a tighter fit follows samples and
/// noise alike more closely.
fn quieter(arrivals: &[Arrivals], scale: f64) -> Vec<Arrivals> {
    arrivals
        .iter()
        .map(|arrivals| Arrivals {
            noise: arrivals.noise * scale,
            ..arrivals.clone()
        })
        .collect()
}

/// One fit of the samples, its passivity settled.
struct Attempt {
    problem: Problem,
    model: RationalModel,
    /// How the final model stands against passivity.
    standing: Standing,
    /// Whether the limit on the order kept the search from an order it would
    /// have tried. Where it did not, this is what a search without one gives.
    limited: bool,
    /// The final model's errors; its passivity is not told before it is proved.
    report: FitReport,
    /// The final model's largest error at a sample as a share of its
    /// tolerance, or of its noise where that is more.
    miss: f64,
    /// Whether the fit, before passivity was settled, met the tolerance it
    /// was asked for.
    fitted: bool,
    /// The largest singular value of the fit, before passivity was settled.
    gain: f64,
}

impl Attempt {
    /// Within the tolerance, and passive where `options` and the data ask
    /// for it.
    fn serves(&self, options: &FitOptions) -> bool {
        self.miss <= 1.0
            && (self.within() || !options.enforce_passivity || !self.problem.passive_data)
    }

    /// Passive, or made so, within the tolerance.
    fn within(&self) -> bool {
        self.miss <= 1.0 && !matches!(self.standing, Standing::Gains { .. })
    }

    /// Whether a tighter fit has nothing to better: sound, or free to gain.
    fn needs_no_other(&self, options: &FitOptions) -> bool {
        self.sound() || !options.enforce_passivity || !self.problem.passive_data
    }

    /// [`Self::within`], at the data's own DC value.
    fn sound(&self) -> bool {
        let moved = match self.standing {
            Standing::Changed { dc_change, .. } => dc_change.is_some(),
            _ => false,
        };
        self.within() && !moved
    }

    /// Whether this attempt's model is the better: passive within the
    /// tolerance before not, at the data's DC value before not, then passive
    /// before not, then within the tolerance before not, then the fewer
    /// poles, then the closer.
    fn better_than(&self, other: &Self) -> bool {
        let rank = |attempt: &Self| {
            (
                !attempt.within(),
                !attempt.sound(),
                matches!(attempt.standing, Standing::Gains { .. }),
                attempt.miss > 1.0,
            )
        };
        let (mine, theirs) = (rank(self), rank(other));
        if mine != theirs {
            return mine < theirs;
        }
        if self.within() {
            self.report.order < other.report.order
        } else {
            self.miss < other.miss
        }
    }

    /// The model, put to the last search of its gain, and its report against
    /// `options`.
    fn proved(
        self,
        samples: &Samples<'_>,
        options: &FitOptions,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        let (mut model, mut report) = (self.model, self.report);
        let (standing, scaled) =
            passivity::prove(&self.problem, &mut model, self.standing, options, abort)?;
        if scaled {
            report = measure(samples, options, Extraction::None, &model);
        }
        report.passivity = match standing {
            Standing::Quiet(_) => ModelPassivity::Passive,
            Standing::Changed { dc_change, .. } => ModelPassivity::Enforced {
                change: report.worst_error,
                dc_change,
            },
            Standing::Gains {
                worst_singular_value,
                frequency_hz,
                kept_out,
            } => ModelPassivity::NotPassive {
                worst_singular_value,
                frequency_hz,
                kept_out,
            },
        };
        Ok((model, report))
    }
}

/// What one fit came to.
enum Tried {
    Model(Box<Attempt>),
    /// Out of reach within the limit on the order, or further from passive
    /// than asked for.
    Further {
        limited: bool,
    },
}

/// The fits [`attempt`] has made of the samples, each at half the tolerance of
/// the one before.
struct Tries {
    /// The best of their models.
    best: Option<Attempt>,
    /// The share of the tolerance the next is fitted within.
    scale: f64,
    /// The last one's search for the order, against that share.
    met: Option<Met>,
    /// Whether the limit on the order kept one from an order it would have
    /// tried. Where it did not, these are what fits without one come to.
    limited: bool,
    /// Whether it did so to one that still met its tolerance.
    cut_short: bool,
}

impl Default for Tries {
    fn default() -> Self {
        Self {
            best: None,
            scale: 1.0,
            met: None,
            limited: false,
            cut_short: false,
        }
    }
}

impl Tries {
    /// Those of these that fits without a limit on the order come to.
    fn without_limit(self) -> Self {
        if self.cut_short {
            return Self::default();
        }
        Self {
            limited: false,
            ..self
        }
    }
}

/// A search for the order that met its tolerance, no limit on the order in
/// its way.
///
/// Another within half of it, on the same data from the same poles, makes the
/// same models to the last bit until one of them misses: half the tolerance
/// doubles every weight, which scales both sides of every least-squares
/// problem alike, and the errors with them. It goes on from the first that
/// does.
struct Met {
    /// The delays the data was fitted with.
    delays: Vec<Vec<f64>>,
    /// How many poles the search started with.
    first: usize,
    /// The search where the round began that met the tolerance.
    last: Search,
    model: RationalModel,
    report: FitReport,
    /// The largest error of the models that met it, those between that round's
    /// and the final one among them.
    most: f64,
}

impl Met {
    /// This, against half the tolerance.
    fn at_half(mut self) -> Self {
        for report in [&mut self.report, &mut self.last.best.1] {
            report.worst_error *= 2.0;
            report.rms_error *= 2.0;
        }
        for (worst, rms) in &mut self.last.history {
            *worst *= 2.0;
            *rms *= 2.0;
        }
        self.most *= 2.0;
        self
    }
}

/// A search for the order between two of its rounds.
#[derive(Clone)]
struct Search {
    /// The poles the next round starts from.
    poles: Vec<Pole>,
    /// The closest model so far, and how close it comes.
    best: (RationalModel, FitReport),
    /// Each round's worst and root-mean-square errors.
    history: Vec<(f64, f64)>,
    /// The largest order known to miss the tolerance.
    short: usize,
}

/// Fit the samples as `options` asks and settle the model's passivity. A
/// model of passive data that enforcement moves past the tolerance is fitted
/// again at half the tolerance, which leaves enforcement more room and
/// usually less to do, for as long as the data can be followed more closely;
/// one within it that enforcement moves off the data's DC value, for as long
/// as the tighter fit gains less to begin with. It goes on from what `tries`
/// have come to.
///
/// With a `limit` the automatic order stops there as well as at the data's
/// own, and a fit that misses the tolerance by then gives no model: another
/// takes its place, and making this one passive could take minutes.
fn attempt(
    samples: &Samples<'_>,
    options: &FitOptions,
    extraction: Extraction<'_>,
    limit: Option<usize>,
    mut tries: Tries,
    abort: &dyn AbortSignal,
) -> Result<Tries, FitError> {
    // A model made passive only beyond the tolerance is fitted again more
    // tightly. The data hold more of the network than the looser fit
    // needed, often resonances just past the band whose poles the looser
    // fit placed by guess, and a model that follows the data more closely
    // is closer to a passive one. The tightening goes on while the data can
    // be followed more closely; once a fit cannot meet its tolerance, a
    // tighter one cannot either. For a DC value alone, a tighter fit further
    // from passive than the one at hand is not worth its enforcement.
    let done = |best: &Attempt| options.order.is_some() || best.needs_no_other(options);
    while !tries.best.as_ref().is_some_and(done) {
        let tighter = options.tighter(tries.scale);
        let below = match &tries.best {
            Some(best) if best.within() => best.gain,
            _ => f64::INFINITY,
        };
        let asked = (&tighter, options);
        let met = &mut tries.met;
        let candidate = match attempt_at(samples, asked, extraction, met, limit, below, abort)? {
            Tried::Model(candidate) => *candidate,
            Tried::Further { limited } => {
                tries.limited |= limited;
                break;
            }
        };
        tries.limited |= candidate.limited;
        tries.cut_short |= candidate.limited;
        tries.scale *= 0.5;
        tries.met = tries.met.map(Met::at_half);
        let fitted = candidate.fitted;
        let last = tries.best.take();
        tries.best = last
            .filter(|last| !candidate.better_than(last))
            .or(Some(candidate));
        if !fitted {
            break;
        }
    }
    Ok(tries)
}

/// Fit the samples within `fitted`'s tolerance, settle the model's
/// passivity, and measure the final model against `measured`'s. The search for
/// the order goes on from the one `met`, which it then takes the place of. No
/// model when the fit misses its tolerance at an order `limit`, or gains
/// `below` or more before it is made passive.
fn attempt_at(
    samples: &Samples<'_>,
    (fitted, measured): (&FitOptions, &FitOptions),
    extraction: Extraction<'_>,
    met: &mut Option<Met>,
    limit: Option<usize>,
    below: f64,
    abort: &dyn AbortSignal,
) -> Result<Tried, FitError> {
    let options = fitted;
    let judged = extraction;
    let quiet: Vec<Arrivals>;
    let mut room = 1.0;
    let extraction = match extraction {
        Extraction::Each(arrivals, poles) => {
            let scale = fitted.absolute_tolerance.max(fitted.relative_tolerance)
                / measured.absolute_tolerance.max(measured.relative_tolerance);
            quiet = quieter(arrivals, scale);
            // What is asked is a passive model within `measured`'s tolerance:
            // a fit is tightened to leave enforcement more of it, not less.
            room = 1.0 / scale;
            Extraction::Each(&quiet, poles)
        }
        other => other,
    };
    let mut problem = Problem::new(samples, options, extraction, limit)?;
    problem.room = room;
    let mut outcome = problem.fit_order(options, met, abort);
    // Far above the band a model is its constant term. A model of passive
    // data whose constant could gain there is fitted again around one that
    // cannot.
    if options.enforce_passivity && problem.passive_data {
        let model = match &outcome {
            Ok((model, _)) => Some(model),
            Err(FitError::NotReached { model, .. }) => Some(model.as_ref()),
            Err(_) => None,
        };
        if let Some(constant) =
            model.and_then(|model| passivity::bounded_constant(model, problem.margin))
        {
            problem.fixed_constant = Some(constant);
            outcome = problem.fit_order(options, &mut None, abort);
        }
    }
    let fitted = outcome.is_ok();
    let limited = problem.limited.load(Ordering::Relaxed);
    if limit.is_some() && matches!(outcome, Err(FitError::NotReached { .. })) {
        return Ok(Tried::Further { limited });
    }
    let mut model = match outcome {
        Ok((model, _)) => model,
        Err(FitError::NotReached { model, .. }) => *model,
        Err(error) => return Err(error),
    };
    let Some((standing, gain)) = passivity::settle(&problem, &mut model, options, below, abort)?
    else {
        return Ok(Tried::Further { limited });
    };
    let report = measure(samples, measured, Extraction::None, &model);
    let miss = match extraction {
        Extraction::Each(..) => measure(samples, measured, judged, &model).worst_error,
        _ => report.worst_error,
    };
    Ok(Tried::Model(Box::new(Attempt {
        problem,
        model,
        standing,
        limited,
        report,
        miss,
        fitted,
        gain,
    })))
}

/// How far under 1 passivity enforcement brings a singular value, as a
/// share of the tolerance of a unit response.
const MARGIN: f64 = 0.1;

/// The scaled data the fit works on.
struct Problem {
    ports: usize,
    omega_scale: f64,
    /// Scaled sample frequencies, `s = j·ω/ω₀`.
    s: Vec<Complex64>,
    /// Each entry's samples with its first delay taken out, entries by rows.
    responses: Vec<Vec<Complex64>>,
    /// Each sample's least-squares weight, the reciprocal of its tolerance.
    weights: Vec<Vec<f64>>,
    dc: Option<Vec<f64>>,
    /// Each entry's weight at DC, as at a sample, where the poles are to
    /// follow the DC value too, and otherwise none.
    dc_weights: Vec<f64>,
    /// For each entry, the first with the same samples, weights, delays and DC
    /// value to the last bit, or itself. A reciprocal or symmetric network's
    /// file has many such entries.
    alike: Vec<usize>,
    /// Each entry's delays in scaled time, ascending.
    delays: Vec<Vec<f64>>,
    /// The turn `e^{-s·(τ_m - τ_0)}` of each of an entry's arrivals after its
    /// first, at every sample.
    later: Vec<Vec<Vec<Complex64>>>,
    /// Whether no sample's largest singular value exceeds 1 by more than
    /// the relative tolerance.
    passive_data: bool,
    /// A constant term every model takes as given, poles and residues
    /// fitted around it; `None` fits it with them.
    fixed_constant: Option<Vec<Vec<f64>>>,
    /// The most poles the automatic order may take, besides the data's own
    /// limit.
    order_limit: Option<usize>,
    /// Whether [`Self::order_limit`] kept a search from an order it would
    /// have tried.
    limited: AtomicBool,
    /// The poles the search for the order starts from; none for its own.
    start: Vec<Pole>,
    /// The threads that share the entries. They start with the first work that
    /// is worth it, and end with the problem.
    team: SharedTeam,
    /// How far under 1 passivity enforcement brings a singular value: a
    /// tenth of the tolerance of a unit response, so the room it leaves
    /// above rounding costs a tenth of the accuracy at most.
    margin: f64,
    /// How many times the tolerance it is fitted within a model made passive
    /// may miss a sample by.
    room: f64,
}

/// Which delays a model takes out of its entries.
#[derive(Clone, Copy)]
enum Extraction<'a> {
    /// None: poles alone follow the data.
    None,
    /// One of each entry whose phase only turns, where that saves poles.
    One,
    /// Those of each entry's arrivals, in scaled time: its waves arrive apart
    /// from each other. The search for the order starts from these poles, or
    /// from none.
    Each(&'a [Arrivals], &'a [Pole]),
}

impl Extraction<'_> {
    /// What the noise in entry `entry`'s samples is not expected to exceed.
    fn noise(&self, entry: usize) -> f64 {
        match self {
            Extraction::Each(arrivals, _) => arrivals[entry].noise,
            _ => 0.0,
        }
    }
}

/// One of the numbers a fit solves for in an entry.
#[derive(Clone, Copy)]
struct Unknown {
    /// Its arrival, in the entry's order.
    arrival: usize,
    /// 0 for the arrival's constant term, and `n + 1` for its coefficient of
    /// the basis function `n`.
    term: usize,
}

/// What the residues for a set of poles were found from. The poles' next move
/// needs the same factors: its unknowns are a numerator like the model's and a
/// scaling function.
struct Numerators {
    /// The poles' basis functions at every sample.
    basis_rows: Vec<Vec<Complex64>>,
    /// The basis functions at DC, where they are real, the constant's first.
    at_dc: Vec<f64>,
    /// What holds each arrival above the band ([`Problem::held`]).
    held: Option<HouseholderQr>,
    /// Whether the constant terms were given and so are not unknowns.
    constants_given: bool,
    /// The term of the first arrival that follows from the DC value.
    eliminated: Option<usize>,
    /// Each entry's factored numerator; none for one solved as another or
    /// past [`NUMERATORS_KEPT`].
    factors: Vec<Option<HouseholderQr>>,
}

/// What one entry is solved for.
struct Residues {
    /// Its residues, one arrival after another.
    coefficients: Vec<f64>,
    /// Each arrival's constant term.
    constants: Vec<f64>,
    /// Its numerator's factors, where solving took any.
    numerator: Option<HouseholderQr>,
}

impl Problem {
    fn new(
        samples: &Samples<'_>,
        options: &FitOptions,
        extraction: Extraction<'_>,
        order_limit: Option<usize>,
    ) -> Result<Self, FitError> {
        let ports = samples.ports;
        let entries = ports * ports;
        if ports == 0 {
            return Err(FitError::Shape("the response has no ports".into()));
        }
        let (relative, absolute) = (options.relative_tolerance, options.absolute_tolerance);
        let total = relative + absolute;
        if relative < 0.0 || absolute < 0.0 || total.is_nan() || total <= 0.0 || total.is_infinite()
        {
            return Err(FitError::Shape(
                "the fit's tolerances are not positive numbers".into(),
            ));
        }
        if samples.frequencies_hz.is_empty() {
            return Err(FitError::Shape("the response has no samples".into()));
        }
        if samples.frequencies_hz.len() != samples.matrices.len()
            || samples
                .matrices
                .iter()
                .any(|matrix| matrix.len() != entries)
            || samples.dc.is_some_and(|dc| dc.len() != entries)
        {
            return Err(FitError::Shape(
                "the response's matrices do not match its ports and frequencies".into(),
            ));
        }
        if samples
            .frequencies_hz
            .windows(2)
            .any(|pair| pair[1] <= pair[0])
            || samples.frequencies_hz[0] < 0.0
        {
            return Err(FitError::Shape(
                "the response's frequencies do not ascend from zero or above".into(),
            ));
        }
        let top = *samples.frequencies_hz.last().unwrap_or(&0.0);
        let omega_scale = if top > 0.0 {
            std::f64::consts::TAU * top
        } else {
            1.0
        };
        let omega: Vec<f64> = samples
            .frequencies_hz
            .iter()
            .map(|f| std::f64::consts::TAU * f / omega_scale)
            .collect();
        let s: Vec<Complex64> = omega.iter().map(|&w| Complex64::new(0.0, w)).collect();
        let mut responses = Vec::with_capacity(entries);
        let mut weights = Vec::with_capacity(entries);
        let mut delays: Vec<Vec<f64>> = Vec::with_capacity(entries);
        let mut later: Vec<Vec<Vec<Complex64>>> = Vec::with_capacity(entries);
        for entry in 0..entries {
            let values: Vec<Complex64> = samples.matrices.iter().map(|m| m[entry]).collect();
            // No model that follows the network is nearer a sample than the
            // sample's own noise.
            let noise = extraction.noise(entry);
            weights.push(
                values
                    .iter()
                    .map(|v| {
                        1.0 / (options.relative_tolerance * v.norm() + options.absolute_tolerance)
                            .max(noise)
                    })
                    .collect(),
            );
            let taus = match extraction {
                Extraction::None => vec![0.0],
                Extraction::One => {
                    vec![delay::estimate(&omega, &values, options.absolute_tolerance)]
                }
                Extraction::Each(arrivals, _) => arrivals[entry].delays.clone(),
            };
            let tau = taus[0];
            responses.push(
                values
                    .iter()
                    .zip(&s)
                    .map(|(v, s)| v * (s * tau).exp())
                    .collect(),
            );
            later.push(
                taus[1..]
                    .iter()
                    .map(|after| s.iter().map(|s| (-s * (after - tau)).exp()).collect())
                    .collect(),
            );
            delays.push(taus);
        }
        // The poles are common to every entry, so the order follows the
        // entry that turns most. Delays are taken out only when that lowers
        // it: one entry's delay is no help while another turns as often.
        if matches!(extraction, Extraction::One) && delays.iter().flatten().any(|&tau| tau > 0.0) {
            let plain: Vec<Vec<Complex64>> = (0..entries)
                .map(|entry| samples.matrices.iter().map(|m| m[entry]).collect())
                .collect();
            if turns(&responses, &weights) >= turns(&plain, &weights) {
                responses = plain;
                delays.iter_mut().flatten().for_each(|tau| *tau = 0.0);
            }
        }
        let limit = passive_limit(options.relative_tolerance);
        let passive_data = samples
            .matrices
            .iter()
            .all(|matrix| dense::top_singular(matrix, ports).value <= limit)
            && samples.dc.is_none_or(|dc| {
                let dc: Vec<Complex64> = dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
                dense::top_singular(&dc, ports).value <= limit
            });
        let margin = MARGIN * total;
        // The model keeps a given DC value exactly, so one that gains, by
        // rounding or within the tolerance, is brought to 1 first: no change
        // elsewhere could. Data that gains beyond its tolerance is kept as
        // it is.
        let dc = samples.dc.map(|dc| {
            let matrix: Vec<Complex64> = dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
            if passive_data && dense::top_singular(&matrix, ports).value > 1.0 {
                // A real matrix's singular vectors share one phase, so the
                // clipped matrix is real.
                clip_singular_values(&matrix, ports, 1.0)
                    .into_iter()
                    .map(|value| value.re)
                    .collect()
            } else {
                dc.to_vec()
            }
        });
        let followed = dc.iter().flatten().filter(|_| options.poles_follow_dc);
        let dc_weights = followed.enumerate().map(|(entry, dc)| {
            let tolerance = options.relative_tolerance * dc.abs() + options.absolute_tolerance;
            1.0 / tolerance.max(extraction.noise(entry))
        });
        let dc_weights: Vec<f64> = dc_weights.collect();
        let same = |a: usize, b: usize| {
            same_bits(&delays[a], &delays[b])
                && dc
                    .as_ref()
                    .is_none_or(|dc| dc[a].to_bits() == dc[b].to_bits())
                && same_bits(&weights[a], &weights[b])
                && responses[a].iter().zip(&responses[b]).all(|(x, y)| {
                    x.re.to_bits() == y.re.to_bits() && x.im.to_bits() == y.im.to_bits()
                })
        };
        let alike = (0..entries)
            .map(|entry| {
                (0..entry)
                    .find(|&other| same(other, entry))
                    .unwrap_or(entry)
            })
            .collect();
        Ok(Self {
            ports,
            omega_scale,
            s,
            responses,
            weights,
            alike,
            dc,
            dc_weights,
            delays,
            later,
            passive_data,
            fixed_constant: None,
            order_limit,
            limited: AtomicBool::new(false),
            team: SharedTeam::new(options.threads.min(entries)),
            start: match extraction {
                Extraction::Each(_, poles) => poles.to_vec(),
                _ => Vec::new(),
            },
            margin,
            room: 1.0,
        })
    }

    /// The arrivals of every entry within the tolerance; `None` when the
    /// samples are too far apart to tell them.
    fn arrivals(&self, abort: &dyn AbortSignal) -> Result<Option<Vec<Found>>, FitError> {
        let omega: Vec<f64> = self.s.iter().map(|s| s.im).collect();
        let mut found = Vec::with_capacity(self.responses.len());
        for (response, weights) in self.responses.iter().zip(&self.weights) {
            poll(abort)?;
            let Some(arrivals) = arrivals::find(&omega, response, weights) else {
                return Ok(None);
            };
            found.push(arrivals);
        }
        Ok(self.tells(&omega, &found).then_some(found))
    }

    /// Look for more arrivals than are in `found`, at `level` times the
    /// tolerance; false, with `found` as it was, when the samples are too far
    /// apart to tell what is there.
    fn closer_arrivals(
        &self,
        found: &mut Vec<Found>,
        level: f64,
        abort: &dyn AbortSignal,
    ) -> Result<bool, FitError> {
        let omega: Vec<f64> = self.s.iter().map(|s| s.im).collect();
        let mut more = found.clone();
        for (entry, arrivals) in more.iter_mut().enumerate() {
            poll(abort)?;
            let (response, weights) = (&self.responses[entry], &self.weights[entry]);
            if arrivals.closer(&omega, response, weights, level).is_none() {
                return Ok(false);
            }
        }
        let tells = self.tells(&omega, &more);
        if tells {
            *found = more;
        }
        Ok(tells)
    }

    /// Whether samples at `omega` tell the arrivals `found` from later ones.
    /// What crosses to another port can come back, and an echo later than the
    /// samples tell would read as an early one.
    fn tells(&self, omega: &[f64], found: &[Found]) -> bool {
        let across = (0..found.len())
            .filter(|entry| entry / self.ports != entry % self.ports)
            .flat_map(|entry| &found[entry].arrivals.delays)
            .fold(0.0_f64, |most, &delay| most.max(delay));
        2.0 * across <= arrivals::longest(omega)
    }

    /// An entry before `entry` whose least-squares problems are its own to the
    /// last bit, so that what solves one solves the other: one [`Self::alike`],
    /// that has the same of the constant terms `given`, where they are.
    fn solved_as(&self, entry: usize, given: Option<&[Vec<f64>]>) -> Option<usize> {
        let other = self.alike[entry];
        let same = given.is_none_or(|given| same_bits(&given[other], &given[entry]));
        (other < entry && same).then_some(other)
    }

    fn sample_count(&self) -> usize {
        self.s.len()
    }

    /// Where to hold a model with poles `poles` above the band, where there is
    /// no data: a log grid up to a decade past the furthest pole, as many
    /// points as the band has samples, each with the poles' basis there.
    fn beyond(&self, poles: &[Pole]) -> Vec<(f64, Vec<Complex64>)> {
        let furthest = poles.iter().fold(1.0_f64, |m, p| m.max(p.value().norm()));
        let count = self.sample_count().max(1);
        (1..=count)
            .map(|i| {
                let omega = ((10.0 * furthest).ln() * i as f64 / count as f64).exp();
                let mut row = Vec::new();
                basis::evaluate(poles, Complex64::new(0.0, omega), &mut row);
                (omega, row)
            })
            .collect()
    }

    /// What asks an arrival to be small above the band, a unit response there
    /// counting as one tolerance at a sample: the triangle `R`, one column
    /// for the constant term and one for each coefficient, for which
    /// `|R·(d, c)|²` is the sum of its squares over [`Self::beyond`]. `None`
    /// where every entry is one arrival, whose poles the band alone decides.
    ///
    /// The band says little of what a long line does above it, and a model
    /// that rises there gains at every ripple.
    fn held(
        &self,
        poles: &[Pole],
        abort: &dyn AbortSignal,
    ) -> Result<Option<HouseholderQr>, FitError> {
        if !self.has_arrivals() {
            return Ok(None);
        }
        let beyond = self.beyond(poles);
        let order = basis::order(poles);
        let mut rows = Matrix::zeros((2 * beyond.len()).max(order + 1), order + 1);
        for (i, (_, row)) in beyond.iter().enumerate() {
            rows.set(2 * i, 0, 1.0);
            for (n, phi) in row.iter().enumerate() {
                rows.set(2 * i, n + 1, phi.re);
                rows.set(2 * i + 1, n + 1, phi.im);
            }
        }
        dense::factor(rows, abort).map(Some)
    }

    /// The most poles the data supports: the relocation's unknowns per entry,
    /// one per pole and a constant for each arrival and one more per pole,
    /// fewer than its equations, two per sample.
    fn largest_order(&self) -> usize {
        let arrivals = self.delays.iter().map(Vec::len).max().unwrap_or(1);
        (2 * self.sample_count()).saturating_sub(arrivals + 3) / (arrivals + 1)
    }

    /// Entry `entry`'s basis at sample `i` over all its coefficients, from
    /// the poles' basis there, `row`: each arrival's turned by its delay
    /// after the first.
    fn entry_row<'r>(
        &self,
        entry: usize,
        i: usize,
        row: &'r [Complex64],
    ) -> std::borrow::Cow<'r, [Complex64]> {
        let later = &self.later[entry];
        if later.is_empty() {
            return row.into();
        }
        let mut whole = Vec::with_capacity((later.len() + 1) * row.len());
        whole.extend_from_slice(row);
        for turn in later {
            whole.extend(row.iter().map(|phi| phi * turn[i]));
        }
        whole.into()
    }

    /// What entry `entry`'s constant terms `constants` add up to at sample
    /// `i`, its first delay taken out.
    fn constant_at(&self, entry: usize, i: usize, constants: &[f64]) -> Complex64 {
        self.later[entry]
            .iter()
            .zip(&constants[1..])
            .fold(Complex64::from(constants[0]), |sum, (turn, d)| {
                sum + turn[i] * d
            })
    }

    /// `model`'s entry `entry` at sample `i`, its first delay taken out, from
    /// the poles' basis there.
    fn fitted(
        &self,
        model: &RationalModel,
        entry: usize,
        i: usize,
        row: &[Complex64],
    ) -> Complex64 {
        let mut arrivals = model.arrivals_of(entry).map(|(_, coefficients, d)| {
            row.iter()
                .zip(coefficients)
                .map(|(phi, c)| phi * c)
                .sum::<Complex64>()
                + d
        });
        let first = arrivals.next().unwrap_or_default();
        arrivals
            .zip(&self.later[entry])
            .fold(first, |sum, (value, turn)| sum + turn[i] * value)
    }

    /// What each arrival after its entry's first weighs over the samples,
    /// against their tolerances, with its entry and its place there.
    fn later_energies(&self, model: &RationalModel) -> Vec<(f64, usize, usize)> {
        let rows = self.basis_rows(&model.poles);
        let mut energies = Vec::new();
        for entry in 0..self.responses.len() {
            for (m, (_, coefficients, d)) in model.arrivals_of(entry).enumerate().skip(1) {
                let energy = rows
                    .iter()
                    .zip(&self.weights[entry])
                    .map(|(row, w)| {
                        let value: Complex64 =
                            row.iter().zip(coefficients).map(|(phi, c)| phi * c).sum();
                        ((value + d) * w).norm_sqr()
                    })
                    .sum();
                energies.push((energy, entry, m));
            }
        }
        energies
    }

    /// The model the coefficients make, in seconds and scaled frequency.
    fn model(
        &self,
        poles: Vec<Pole>,
        coefficients: Vec<Vec<f64>>,
        constants: Vec<Vec<f64>>,
    ) -> RationalModel {
        RationalModel {
            ports: self.ports,
            omega_scale: self.omega_scale,
            poles,
            coefficients,
            constants,
            delays_s: self
                .delays
                .iter()
                .map(|delays| delays.iter().map(|tau| tau / self.omega_scale).collect())
                .collect(),
        }
    }

    /// The smallest model within tolerance, or the fixed order's model. The
    /// automatic order's search goes on from the one `met` where that made the
    /// same models up to there, and takes its place unless the limit on the
    /// order changed it.
    fn fit_order(
        &self,
        options: &FitOptions,
        met: &mut Option<Met>,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        let supported = self.largest_order();
        let largest = supported.min(self.order_limit.unwrap_or(supported));
        if let Some(order) = options.order {
            let order = order.min(supported);
            if order == 0 {
                let (model, report, _) = self.identify(&[], abort)?;
                return Ok((model, report));
            }
            let mut poles = self.starting_poles(order);
            return self.settle_poles(&mut poles, 10, abort);
        }
        // A constant first: an attenuator or a thru needs no poles.
        let (model, report, _) = self.identify(&[], abort)?;
        if report.worst_error <= 1.0 {
            return Ok((model, report));
        }
        let missed = |(model, report)| FitError::NotReached {
            model: Box::new(model),
            report: Box::new(report),
        };
        if largest == 0 {
            return Err(missed((model, report)));
        }
        // The search starts with a pole for each turn the data makes: a
        // response that ripples across the band gains little from fewer. Where
        // the ripple is one arrival against another their delays make it, and
        // the search starts with a pair.
        let turns = if self.has_arrivals() { 2 } else { self.turns() };
        let first = turns.clamp(2, largest.max(2)).min(largest);
        if largest < supported && turns > largest {
            self.limited.store(true, Ordering::Relaxed);
        }
        let known = met
            .as_ref()
            .filter(|met| met.first == first && self.start.is_empty() && self.has_delays(met));
        let mut search = match known {
            Some(known) if known.most <= 1.0 => {
                return Ok((known.model.clone(), known.report.clone()));
            }
            Some(known) => known.last.clone(),
            None => Search {
                poles: self.starting_poles(first),
                best: (model, report),
                history: Vec::new(),
                short: 0,
            },
        };
        if !self.start.is_empty() {
            // No fewer were enough where these come from.
            search.poles = self.start.clone();
            search.short = basis::order(&search.poles) - 1;
        }
        loop {
            let last = search.clone();
            let Search {
                poles,
                best,
                history,
                short,
            } = &mut search;
            let iterations = if history.is_empty() { 10 } else { 5 };
            let (model, report) = self.settle_poles(poles, iterations, abort)?;
            let rms = report.rms_error;
            if report.worst_error < best.1.worst_error {
                *best = (model, report);
            }
            if best.1.worst_error <= 1.0 {
                let (model, report, most) = self.back_off(search.best, search.short, abort)?;
                if !self.limited.load(Ordering::Relaxed) {
                    *met = Some(Met {
                        delays: self.delays.clone(),
                        first,
                        last,
                        model: model.clone(),
                        report: report.clone(),
                        most,
                    });
                }
                return Ok((model, report));
            }
            history.push((best.1.worst_error, rms));
            let order = basis::order(poles);
            *short = order.max(*short);
            // Stop when the order is the data's limit, or when four more
            // rounds of poles improved neither the worst error nor the
            // overall one by a tenth. A response that ripples over the whole
            // band, a long line's, gains little at its worst sample until
            // nearly every ripple has its poles, while its overall error
            // falls round by round.
            let stalled = history.len() > 4 && {
                let (worst, rms) = history[history.len() - 1];
                let (worst_before, rms_before) = history[history.len() - 5];
                worst > 0.9 * worst_before && rms > 0.9 * rms_before
            };
            if largest < supported && !stalled && order + 2 * (order / 4).max(1) > largest {
                self.limited.store(true, Ordering::Relaxed);
            }
            if order >= largest || stalled {
                return Err(missed(search.best));
            }
            // The order grows by half again each round, so a response that
            // needs many poles reaches them in a few rounds.
            let pairs = order / 2;
            let more = (pairs / 2).max(1).min((largest - order) / 2);
            if more == 0 {
                poles.push(Pole::Real(-self.lowest_omega()));
            } else {
                self.add_poles(poles, &best.0, more);
            }
        }
    }

    /// The smallest model within tolerance between `short`, an order known
    /// to miss it, and that of `best`, and the largest error of any that was
    /// within it on the way: the order grows by half again each round,
    /// so the round that reaches the tolerance can overshoot it by many
    /// poles, which the data then barely determines. The poles whose terms
    /// weigh least over the samples go, and the rest are relocated, while
    /// the model stays within tolerance: half of the poles in question at a
    /// time, then half as many where that is too many, down to one.
    fn back_off(
        &self,
        mut best: (RationalModel, FitReport),
        short: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport, f64), FitError> {
        let mut within = best.1.worst_error;
        // The most poles to take away at once, by their states.
        let mut most = usize::MAX;
        loop {
            let poles = &best.0.poles;
            let width = |pole: &Pole| pole.width();
            let Some(weakest) = poles.iter().map(width).min() else {
                break;
            };
            let order = basis::order(poles);
            if order - weakest <= short {
                break;
            }
            poll(abort)?;
            let rows = self.basis_rows(poles);
            let mut column = 0;
            let mut energies = Vec::with_capacity(poles.len());
            for pole in poles {
                let span = column..column + width(pole);
                let mut energy = 0.0;
                for (entry, weights) in self.weights.iter().enumerate() {
                    for (i, (row, w)) in rows.iter().zip(weights).enumerate() {
                        let mut arrivals = best.0.arrivals_of(entry).map(|(_, c, _)| {
                            span.clone().map(|n| row[n] * c[n]).sum::<Complex64>()
                        });
                        let first = arrivals.next().unwrap_or_default();
                        let term = arrivals
                            .zip(&self.later[entry])
                            .fold(first, |sum, (term, turn)| sum + turn[i] * term);
                        energy += (term * w).norm_sqr();
                    }
                }
                energies.push(energy);
                column += width(pole);
            }
            let mut lightest: Vec<usize> = (0..poles.len()).collect();
            lightest.sort_by(|&a, &b| energies[a].total_cmp(&energies[b]));
            let wanted = most.min((order - short) / 2);
            let mut dropped = vec![false; poles.len()];
            let mut states = 0;
            for &pole in &lightest {
                let more = states + width(&poles[pole]);
                if states > 0 && more > wanted {
                    break;
                }
                dropped[pole] = true;
                states = more;
            }
            let mut fewer: Vec<Pole> = poles
                .iter()
                .zip(&dropped)
                .filter(|&(_, &dropped)| !dropped)
                .map(|(&pole, _)| pole)
                .collect();
            let single = poles.len() - fewer.len() == 1;
            let (model, report) = self.settle_poles(&mut fewer, 5, abort)?;
            if report.worst_error <= 1.0 {
                within = report.worst_error.max(within);
                best = (model, report);
            } else if single {
                break;
            } else {
                most = states / 2;
            }
        }
        Ok((best.0, best.1, within))
    }

    /// Whether `met` was a search of this data: the samples are the same, and
    /// so are the delays taken out of them.
    fn has_delays(&self, met: &Met) -> bool {
        let same = |(a, b): (&Vec<f64>, &Vec<f64>)| same_bits(a, b);
        self.delays.iter().zip(&met.delays).all(same)
    }

    /// Relocate `poles` up to `iterations` times, keeping the best model seen.
    fn settle_poles(
        &self,
        poles: &mut Vec<Pole>,
        iterations: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        let (model, report, mut numerators) = self.identify(poles, abort)?;
        let mut best = (model, report);
        for _ in 0..iterations {
            let moved = self.relocate(poles, numerators, abort)?;
            let change = pole_change(poles, &moved);
            *poles = moved;
            let (model, report, next) = self.identify(poles, abort)?;
            numerators = next;
            if report.worst_error < best.1.worst_error {
                best = (model, report);
            }
            if change < 1e-6 || best.1.worst_error <= 1.0 {
                break;
            }
        }
        *poles = best.0.poles.clone();
        Ok(best)
    }

    /// [`turns`] of the problem's responses.
    fn turns(&self) -> usize {
        turns(&self.responses, &self.weights)
    }

    /// The smallest positive scaled frequency sampled, or a thousandth of
    /// the band when only DC is.
    fn lowest_omega(&self) -> f64 {
        self.s
            .iter()
            .map(|s| s.im)
            .find(|&w| w > 0.0)
            .unwrap_or(1e-3)
            .min(1.0)
    }

    /// `order` starting poles: pairs `-β/100 ± jβ` spread over the band,
    /// evenly on a log scale when it spans more than two decades, and one
    /// real pole when the order is odd.
    fn starting_poles(&self, order: usize) -> Vec<Pole> {
        let low = self.lowest_omega();
        let high = 1.0_f64;
        let pairs = order / 2;
        let logarithmic = high / low > 100.0;
        let mut poles: Vec<Pole> = (0..pairs)
            .map(|m| {
                let t = if pairs == 1 {
                    0.5
                } else {
                    m as f64 / (pairs - 1) as f64
                };
                let beta = if logarithmic {
                    low * (high / low).powf(t)
                } else {
                    low + (high - low) * t
                };
                Pole::Pair(Complex64::new(-beta / 100.0, beta))
            })
            .collect();
        if order % 2 == 1 {
            poles.push(Pole::Real(-low));
        }
        poles
    }

    /// Add `pairs` pole pairs where the model is furthest from the data, no
    /// two within a hundredth of each other's frequency.
    fn add_poles(&self, poles: &mut Vec<Pole>, model: &RationalModel, pairs: usize) {
        let mut worst: Vec<(f64, f64)> = Vec::with_capacity(self.sample_count());
        let mut basis = Vec::new();
        for (i, &s) in self.s.iter().enumerate() {
            basis::evaluate(&model.poles, s, &mut basis);
            let mut error = 0.0_f64;
            for (entry, response) in self.responses.iter().enumerate() {
                let fitted = self.fitted(model, entry, i, &basis);
                error = error.max((fitted - response[i]).norm() * self.weights[entry][i]);
            }
            worst.push((error, s.im));
        }
        worst.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut chosen: Vec<f64> = Vec::new();
        for (_, omega) in worst {
            if chosen.len() == pairs {
                break;
            }
            let omega = omega.max(self.lowest_omega());
            if chosen
                .iter()
                .any(|&other| (omega - other).abs() < 0.01 * omega.max(other))
            {
                continue;
            }
            chosen.push(omega);
        }
        while chosen.len() < pairs {
            chosen.push(self.lowest_omega() * (chosen.len() + 2) as f64);
        }
        for omega in chosen {
            poles.push(Pole::Pair(Complex64::new(-omega / 100.0, omega)));
        }
    }

    /// One relocation: fit the scaling function `σ(s) = Σ c̃_n·φ_n(s) + d̃`
    /// with every entry, in the fast form, and return its zeros as the new
    /// poles. A fixed constant term is taken out of each entry first and the
    /// rest fitted without one, so the model tends to it far above the band.
    /// `numerators` are those the residues for `poles` were found from.
    fn relocate(
        &self,
        poles: &[Pole],
        numerators: Numerators,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Pole>, FitError> {
        let order = basis::order(poles);
        if order == 0 {
            return Ok(Vec::new());
        }
        let samples = self.sample_count();
        let width = order + 1;
        let rows = self.responses.len() * width + 1;
        let basis_rows = &numerators.basis_rows;
        let mut stacked = Matrix::zeros(rows, width);
        let given = self.fixed_constant.as_deref();
        let mut energy = 0.0;
        for (entry, weights) in self.weights.iter().enumerate() {
            for (f, w) in self.targets(entry, given).iter().zip(weights) {
                energy += (f * w).norm_sqr();
            }
        }
        let triangles = self.each_apart(given, &numerators, |entry| {
            poll(abort)?;
            self.scaling_triangle(entry, &numerators, abort)
        })?;
        for (entry, triangle) in triangles.iter().enumerate() {
            let Some(qr) = triangle else {
                let other = self.alike[entry];
                for r in 0..width {
                    for c in r..width {
                        let value = stacked.at(other * width + r, c);
                        stacked.set(entry * width + r, c, value);
                    }
                }
                continue;
            };
            for r in 0..qr.rows().min(width) {
                for c in r..width {
                    stacked.set(entry * width + r, c, qr.r(r, c));
                }
            }
        }
        // Relaxation: the real part of σ summed over the samples is fixed,
        // which leaves d̃ free and keeps the trivial σ = 0 out.
        let scale = energy.sqrt() / samples as f64;
        let last = rows - 1;
        for n in 0..order {
            let sum: f64 = basis_rows.iter().map(|row| row[n].re).sum();
            stacked.set(last, n, scale * sum);
        }
        stacked.set(last, order, scale * samples as f64);
        let mut rhs = Matrix::zeros(rows, 1);
        rhs.set(last, 0, scale * samples as f64);
        let mut staggered = stacked.clone();
        staggered.stagger(&mut rhs);
        let solution = dense::least_squares(staggered, rhs, abort)?;
        let mut d = solution.at(order, 0);
        let mut c: Vec<f64> = (0..order).map(|n| solution.at(n, 0)).collect();
        // A vanishing or enormous d̃ is fixed at the bound and c̃ refitted
        // without relaxation, as `vectfit3` does.
        if !(1e-8..=1e8).contains(&d.abs()) {
            d = d
                .abs()
                .clamp(1e-8, 1e8)
                .copysign(if d == 0.0 { 1.0 } else { d });
            let mut a = Matrix::zeros(rows - 1, order);
            let mut b = Matrix::zeros(rows - 1, 1);
            for r in 0..rows - 1 {
                for n in 0..order {
                    a.set(r, n, stacked.at(r, n));
                }
                b.set(r, 0, -stacked.at(r, order) * d);
            }
            let refit = dense::least_squares(a, b, abort)?;
            c = (0..order).map(|n| refit.at(n, 0)).collect();
        }
        let (mut h, b) = basis::realisation(poles);
        for (row, bi) in h.iter_mut().zip(&b) {
            for (value, ci) in row.iter_mut().zip(&c) {
                *value -= bi * ci / d;
            }
        }
        let eigenvalues = eigenvalues(&h, abort)?;
        Ok(basis::poles_from_eigenvalues(&eigenvalues)
            .into_iter()
            .map(Pole::stabilized)
            .map(|pole| {
                if self.has_arrivals() {
                    past_the_band(pole)
                } else {
                    pole
                }
            })
            .collect())
    }

    /// What entry `entry` asks of the scaling function that moves the poles,
    /// factored: its columns, with what the entry's own numerator can make of
    /// them taken out.
    fn scaling_triangle(
        &self,
        entry: usize,
        numerators: &Numerators,
        abort: &dyn AbortSignal,
    ) -> Result<HouseholderQr, FitError> {
        let basis_rows = &numerators.basis_rows;
        let samples = self.sample_count();
        let width = basis_rows.first().map_or(0, Vec::len) + 1;
        let targets = self.targets(entry, self.fixed_constant.as_deref());
        let made;
        let numerator = match &numerators.factors[entry] {
            Some(numerator) => numerator,
            None => {
                made = self.numerator(entry, numerators, abort)?;
                &made
            }
        };
        // The scaling function's columns, brought to where the numerator's
        // leave them: what is under the numerator's rows is the scaling
        // function's alone.
        let mut scaling = Matrix::zeros(numerator.rows(), width);
        for (i, (f, w)) in targets.iter().zip(&self.weights[entry]).enumerate() {
            for n in 0..width {
                let g = match basis_rows[i].get(n) {
                    Some(phi) => -(f * (phi * w)),
                    None => -(f * w),
                };
                scaling.set(i, n, g.re);
                scaling.set(samples + i, n, g.im);
            }
        }
        let left = self.dc_left(entry, self.fixed_constant.as_deref());
        if let (Some(left), Some(w)) = (left, self.dc_weights.get(entry)) {
            for n in 0..width {
                // The scaling function's constant is its last term.
                let phi = numerators.at_dc[(n + 1) % width];
                scaling.set(2 * samples, n, -(left * w * phi));
            }
        }
        dense::turn(numerator, &mut scaling, abort)?;
        dense::factor(scaling.rows_from(numerator.cols()), abort)
    }

    /// `work` for each entry not solved as another ([`Self::solved_as`]) with
    /// the constant terms `given`, and nothing for one that is. The team shares
    /// the entries where their factors, of the size of `numerators`, are work
    /// enough; what comes of an entry depends on that entry alone, so a team of
    /// any size gives the same.
    fn each_apart<T: Send>(
        &self,
        given: Option<&[Vec<f64>]>,
        numerators: &Numerators,
        work: impl Fn(usize) -> Result<T, FitError> + Sync,
    ) -> Result<Vec<Option<T>>, FitError> {
        let entries: Vec<usize> = (0..self.responses.len())
            .filter(|&entry| self.solved_as(entry, given).is_none())
            .collect();
        let cost: u64 = entries
            .iter()
            .map(|&entry| {
                let (rows, columns) = self.numerator_size(entry, numerators);
                (rows * columns) as u64 * columns as u64
            })
            .sum();
        let mut all: Vec<Option<T>> = self.responses.iter().map(|_| None).collect();
        let mut done: Vec<Option<Result<T, FitError>>> = entries.iter().map(|_| None).collect();
        let team = if cost < LEAST_SHARED {
            SharedTeam::default()
        } else {
            self.team.clone()
        };
        team.lock()
            .for_each_mut(&mut done, |at, done| *done = Some(work(entries[at])));
        for (&entry, done) in entries.iter().zip(done) {
            all[entry] = done.transpose()?;
        }
        Ok(all)
    }

    /// The rows and columns of entry `entry`'s numerator.
    fn numerator_size(&self, entry: usize, numerators: &Numerators) -> (usize, usize) {
        let order = numerators.basis_rows.first().map_or(0, Vec::len);
        let arrivals = self.later[entry].len() + 1;
        let above = match numerators.held {
            Some(_) => arrivals * (order + 1),
            None => 0,
        };
        let terms = order + usize::from(!numerators.constants_given);
        (self.data_rows() + above, arrivals * terms)
    }

    /// The rows an entry's data has in its numerator: each sample's real part
    /// and its imaginary part, and the DC value where the poles follow it.
    fn data_rows(&self) -> usize {
        2 * self.sample_count() + usize::from(!self.dc_weights.is_empty())
    }

    /// What the constant terms `given` leave of entry `entry`'s DC value.
    fn dc_left(&self, entry: usize, given: Option<&[Vec<f64>]>) -> Option<f64> {
        let given = given.map_or(0.0, |given| given[entry].iter().sum::<f64>());
        self.dc.as_ref().map(|dc| dc[entry] - given)
    }

    /// Whether an entry has more than one arrival.
    fn has_arrivals(&self) -> bool {
        self.later.iter().any(|later| !later.is_empty())
    }

    /// Every sample's basis row.
    fn basis_rows(&self, poles: &[Pole]) -> Vec<Vec<Complex64>> {
        self.s
            .iter()
            .map(|&s| {
                let mut row = Vec::new();
                basis::evaluate(poles, s, &mut row);
                row
            })
            .collect()
    }

    /// Entry `entry`'s samples, less what the constant terms `given` add up to
    /// there.
    fn targets(&self, entry: usize, given: Option<&[Vec<f64>]>) -> Vec<Complex64> {
        let response = &self.responses[entry];
        match given {
            Some(given) => (0..response.len())
                .map(|i| response[i] - self.constant_at(entry, i, &given[entry]))
                .collect(),
            None => response.clone(),
        }
    }

    /// The unknowns of entry `entry`'s numerator with `order` poles, each a
    /// column of its matrix. The one `eliminated`, of the first arrival, comes
    /// first.
    fn unknowns(
        &self,
        entry: usize,
        order: usize,
        constants_given: bool,
        eliminated: Option<usize>,
    ) -> Vec<Unknown> {
        let least = usize::from(constants_given);
        let mut unknowns: Vec<Unknown> = (0..=self.later[entry].len())
            .flat_map(|arrival| (least..=order).map(move |term| Unknown { arrival, term }))
            .collect();
        if let Some(term) = eliminated {
            unknowns[..=term - least].rotate_right(1);
        }
        unknowns
    }

    /// Entry `entry`'s numerator factored: every unknown's basis function,
    /// turned as its arrival is, at every sample over the sample's tolerance,
    /// real parts over imaginary ones; under them the same at DC, where the
    /// poles follow its value; and under that what holds each arrival above
    /// the band.
    fn numerator(
        &self,
        entry: usize,
        numerators: &Numerators,
        abort: &dyn AbortSignal,
    ) -> Result<HouseholderQr, FitError> {
        let Numerators {
            basis_rows, held, ..
        } = numerators;
        let samples = self.sample_count();
        let order = basis_rows.first().map_or(0, Vec::len);
        let unknowns = self.unknowns(
            entry,
            order,
            numerators.constants_given,
            numerators.eliminated,
        );
        let (later, weights) = (&self.later[entry], &self.weights[entry]);
        let (rows, columns) = self.numerator_size(entry, numerators);
        let mut a = Matrix::zeros(rows, columns);
        for (column, unknown) in unknowns.iter().enumerate() {
            let values = a.column_mut(column);
            for (i, w) in weights.iter().enumerate() {
                let value = match unknown.term.checked_sub(1) {
                    Some(n) => basis_rows[i][n] * w,
                    None => Complex64::from(*w),
                };
                let value = match unknown.arrival.checked_sub(1) {
                    Some(m) => value * later[m][i],
                    None => value,
                };
                values[i] = value.re;
                values[samples + i] = value.im;
            }
            // No arrival has turned at DC.
            if let Some(w) = self.dc_weights.get(entry) {
                values[2 * samples] = numerators.at_dc[unknown.term] * w;
            }
            if let Some(held) = held {
                let first = self.data_rows() + unknown.arrival * (order + 1);
                for r in 0..=unknown.term {
                    values[first + r] = held.r(r, unknown.term);
                }
            }
        }
        dense::factor(a, abort)
    }

    /// The residues and constants for fixed `poles`, by weighted least
    /// squares per entry, with the DC value held exactly when it is given;
    /// how close the model comes; and what they were found from, which
    /// [`Self::relocate`] goes on from.
    fn identify(
        &self,
        poles: &[Pole],
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport, Numerators), FitError> {
        self.identify_around(poles, self.fixed_constant.as_deref(), abort)
    }

    /// [`Self::identify`] with the constant terms `given`, or fitted with the
    /// residues.
    fn identify_around(
        &self,
        poles: &[Pole],
        given: Option<&[Vec<f64>]>,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport, Numerators), FitError> {
        let order = basis::order(poles);
        // The constant's basis function is 1, and the poles' are real at DC.
        let mut at_dc = Vec::new();
        basis::evaluate(poles, Complex64::new(0.0, 0.0), &mut at_dc);
        let at_dc: Vec<f64> = std::iter::once(1.0)
            .chain(at_dc.iter().map(|value| value.re))
            .collect();
        // With a DC value one unknown of the first arrival is what the others
        // leave of it: the constant, or where that is given the residue whose
        // basis function weighs most at DC.
        let eliminated = match (&self.dc, given) {
            (None, _) => None,
            (Some(_), None) => Some(0),
            (Some(_), Some(_)) => (1..=order)
                .max_by(|&a, &b| at_dc[a].abs().total_cmp(&at_dc[b].abs()))
                .filter(|&term| at_dc[term] != 0.0),
        };
        let mut numerators = Numerators {
            basis_rows: self.basis_rows(poles),
            at_dc,
            held: self.held(poles, abort)?,
            constants_given: given.is_some(),
            eliminated,
            factors: Vec::with_capacity(self.responses.len()),
        };
        // The factors kept are the first entries' that fit, however many
        // threads make them.
        let mut room = NUMERATORS_KEPT;
        let keeps: Vec<bool> = (0..self.responses.len())
            .map(|entry| {
                let (rows, columns) = self.numerator_size(entry, &numerators);
                let rest = match self.solved_as(entry, given) {
                    Some(_) => None,
                    None => room.checked_sub(rows * columns),
                };
                room = rest.unwrap_or(room);
                rest.is_some()
            })
            .collect();
        let solved = self.each_apart(given, &numerators, |entry| {
            poll(abort)?;
            let mut solved = self.residues(entry, given, &numerators, abort)?;
            solved.numerator = solved.numerator.filter(|_| keeps[entry]);
            Ok(solved)
        })?;
        let mut coefficients: Vec<Vec<f64>> = Vec::with_capacity(self.responses.len());
        let mut constants: Vec<Vec<f64>> = Vec::with_capacity(self.responses.len());
        for (entry, solved) in solved.into_iter().enumerate() {
            let solved = solved.unwrap_or_else(|| {
                let other = self.alike[entry];
                Residues {
                    coefficients: coefficients[other].clone(),
                    constants: constants[other].clone(),
                    numerator: None,
                }
            });
            coefficients.push(solved.coefficients);
            constants.push(solved.constants);
            numerators.factors.push(solved.numerator);
        }
        let model = self.model(poles.to_vec(), coefficients, constants);
        let report = self.assess(&model, &numerators.basis_rows);
        Ok((model, report, numerators))
    }

    /// Entry `entry`'s residues and constant terms.
    fn residues(
        &self,
        entry: usize,
        given: Option<&[Vec<f64>]>,
        numerators: &Numerators,
        abort: &dyn AbortSignal,
    ) -> Result<Residues, FitError> {
        let Numerators {
            at_dc, eliminated, ..
        } = numerators;
        let (samples, order, eliminated) = (self.sample_count(), at_dc.len() - 1, *eliminated);
        let arrivals = self.later[entry].len() + 1;
        let unknowns = self.unknowns(entry, order, given.is_some(), eliminated);
        let gradient: Vec<f64> = unknowns.iter().map(|unknown| at_dc[unknown.term]).collect();
        let left = self.dc_left(entry, given);
        let equality = left
            .filter(|_| eliminated.is_some())
            .map(|left| (&gradient[..], left));
        let mut factors = None;
        let solution = if unknowns.len() == usize::from(equality.is_some()) {
            equality
                .iter()
                .map(|(gradient, left)| left / gradient[0])
                .collect()
        } else {
            let numerator = self.numerator(entry, numerators, abort)?;
            let mut target = Matrix::zeros(numerator.rows(), 1);
            let targets = self.targets(entry, given);
            for (i, (f, w)) in targets.iter().zip(&self.weights[entry]).enumerate() {
                let f = f * w;
                target.set(i, 0, f.re);
                target.set(samples + i, 0, f.im);
            }
            if let (Some(left), Some(w)) = (left, self.dc_weights.get(entry)) {
                target.set(2 * samples, 0, left * w);
            }
            if let (Some(held), Some(given)) = (&numerators.held, given) {
                for (arrival, d) in given[entry].iter().enumerate() {
                    let row = self.data_rows() + arrival * (order + 1);
                    target.set(row, 0, -d * held.r(0, 0));
                }
            }
            let solution =
                dense::damped_solution(&numerator, target, equality, RESIDUE_DAMPING, abort)?;
            factors = Some(numerator);
            solution
        };
        let mut coefficients = vec![0.0; arrivals * order];
        let mut constants = given.map_or_else(|| vec![0.0; arrivals], |given| given[entry].clone());
        for (unknown, value) in unknowns.iter().zip(solution) {
            match unknown.term.checked_sub(1) {
                Some(n) => coefficients[unknown.arrival * order + n] = value,
                None => constants[unknown.arrival] = value,
            }
        }
        Ok(Residues {
            coefficients,
            constants,
            numerator: factors,
        })
    }

    /// How far `model` is from the data, as a share of each sample's
    /// tolerance.
    fn assess(&self, model: &RationalModel, basis_rows: &[Vec<Complex64>]) -> FitReport {
        let mut report = FitReport {
            order: model.order(),
            worst_error: 0.0,
            worst_frequency_hz: 0.0,
            worst_entry: (0, 0),
            rms_error: 0.0,
            passivity: ModelPassivity::Passive,
            delay_extracted: self.delays.iter().flatten().any(|&tau| tau > 0.0),
        };
        let mut squares = 0.0;
        for (entry, response) in self.responses.iter().enumerate() {
            for (i, row) in basis_rows.iter().enumerate() {
                let fitted = self.fitted(model, entry, i, row);
                let error = (fitted - response[i]).norm() * self.weights[entry][i];
                squares += error * error;
                if error > report.worst_error || !error.is_finite() {
                    report.worst_error = if error.is_finite() {
                        error
                    } else {
                        f64::INFINITY
                    };
                    report.worst_frequency_hz =
                        self.s[i].im * self.omega_scale / std::f64::consts::TAU;
                    report.worst_entry = (entry / self.ports, entry % self.ports);
                }
            }
        }
        let count = (self.responses.len() * basis_rows.len()).max(1);
        report.rms_error = (squares / count as f64).sqrt();
        report
    }
}

/// How far `model` is from `samples`, as a share of each sample's tolerance
/// in `options`, or of the noise `extraction` found in it where that is more.
fn measure(
    samples: &Samples<'_>,
    options: &FitOptions,
    extraction: Extraction<'_>,
    model: &RationalModel,
) -> FitReport {
    let mut report = FitReport {
        order: model.order(),
        worst_error: 0.0,
        worst_frequency_hz: 0.0,
        worst_entry: (0, 0),
        rms_error: 0.0,
        passivity: ModelPassivity::Passive,
        delay_extracted: model.has_delay(),
    };
    let mut squares = 0.0;
    for (&frequency, data) in samples.frequencies_hz.iter().zip(samples.matrices) {
        for (entry, (value, target)) in model.at_frequency(frequency).iter().zip(data).enumerate() {
            let tolerance = options.relative_tolerance * target.norm() + options.absolute_tolerance;
            let error = (value - target).norm() / tolerance.max(extraction.noise(entry));
            squares += error * error;
            if error > report.worst_error || !error.is_finite() {
                report.worst_error = if error.is_finite() {
                    error
                } else {
                    f64::INFINITY
                };
                report.worst_frequency_hz = frequency;
                report.worst_entry = (entry / model.ports, entry % model.ports);
            }
        }
    }
    let count = (samples.matrices.len() * model.ports * model.ports).max(1);
    report.rms_error = (squares / count as f64).sqrt();
    report
}

/// The most turns any of `responses` makes across the band: the number of
/// times its real or imaginary part turns back by more than its tolerance,
/// each needing about one pole to follow.
fn turns(responses: &[Vec<Complex64>], weights: &[Vec<f64>]) -> usize {
    let mut most = 0;
    for (response, weights) in responses.iter().zip(weights) {
        for part in [|v: Complex64| v.re, |v: Complex64| v.im] {
            let mut count = 0;
            // The last extreme and whether the part was rising to it.
            let mut extreme = part(response[0]);
            let mut rising: Option<bool> = None;
            for (value, w) in response.iter().zip(weights).skip(1) {
                let x = part(*value);
                let tolerance = 1.0 / w;
                match rising {
                    None => {
                        if (x - extreme).abs() > tolerance {
                            rising = Some(x > extreme);
                            extreme = x;
                        }
                    }
                    Some(up) => {
                        if (up && x > extreme) || (!up && x < extreme) {
                            extreme = x;
                        } else if (x - extreme).abs() > tolerance {
                            count += 1;
                            rising = Some(!up);
                            extreme = x;
                        }
                    }
                }
            }
            most = most.max(count);
        }
    }
    most
}

/// `pole`, or for one past the band, whose top is 1, that peaks there, the one
/// as far from the band's top whose terms do not. The data tells a pole past
/// the band by that distance alone, not how it is damped, and a model with
/// delays turns a peak into gain at every ripple. A pole falls as far to the
/// left as it is up peaks nowhere; one nearer than that is put straight left
/// of the band's top.
fn past_the_band(pole: Pole) -> Pole {
    let top = Complex64::new(0.0, 1.0);
    match pole {
        Pole::Pair(value) if value.im > 1.0 && value.im > -value.re => {
            let far = (value - top).norm();
            Pole::Pair(if far * far > 0.5 {
                Complex64::new(-1.0, 1.0) * 0.5 * (1.0 + (2.0 * far * far - 1.0).sqrt())
            } else {
                top - far
            })
        }
        _ => pole,
    }
}

/// Whether `a` and `b` are the same numbers to the last bit.
fn same_bits(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
}

/// The largest relative move between two pole lists, or infinity when they
/// differ in shape.
fn pole_change(before: &[Pole], after: &[Pole]) -> f64 {
    if before.len() != after.len() {
        return f64::INFINITY;
    }
    let mut sorted_before: Vec<Complex64> = before.iter().map(|p| p.value()).collect();
    let mut sorted_after: Vec<Complex64> = after.iter().map(|p| p.value()).collect();
    let key = |a: &Complex64, b: &Complex64| a.im.total_cmp(&b.im).then(a.re.total_cmp(&b.re));
    sorted_before.sort_by(key);
    sorted_after.sort_by(key);
    sorted_before
        .iter()
        .zip(&sorted_after)
        .map(|(a, b)| (a - b).norm() / a.norm().max(f64::MIN_POSITIVE))
        .fold(0.0, f64::max)
}

/// The eigenvalues of a real square matrix, from the dense eigensolver,
/// which polls `abort`.
fn eigenvalues(matrix: &[Vec<f64>], abort: &dyn AbortSignal) -> Result<Vec<Complex64>, FitError> {
    use rspice_matrix::{DenseEigenspectrumError, DenseSchurForm, qualified_dense_eigenspectrum};
    if matrix.is_empty() {
        return Ok(Vec::new());
    }
    let tolerance = 1e-6;
    let attempt =
        |form| qualified_dense_eigenspectrum(matrix, form, tolerance, &|| abort.is_aborted());
    match attempt(DenseSchurForm::Real).or_else(|error| match error {
        DenseEigenspectrumError::Aborted => Err(error),
        _ => attempt(DenseSchurForm::Complex),
    }) {
        Ok(spectrum) => Ok(spectrum.eigenvalues),
        Err(DenseEigenspectrumError::Aborted) => Err(FitError::Aborted),
        Err(error) => Err(FitError::Eigen(error.to_string())),
    }
}

fn poll(abort: &dyn AbortSignal) -> Result<(), FitError> {
    if abort.is_aborted() {
        Err(FitError::Aborted)
    } else {
        Ok(())
    }
}
