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
//! - **Delay** is taken out of each entry first when its phase turns with
//!   frequency, so a long line needs few poles ([`delay`]).
//! - **Passivity** of the model is checked by the Hamiltonian test and
//!   enforced by small residue changes when they keep the model within its
//!   tolerance of the fit ([`passivity`]).
//!
//! Frequencies are scaled by the top of the band before anything else, so
//! every pole and residue is of order one; the realisation carries the scale.

mod basis;
mod delay;
mod dense;
mod passivity;
#[cfg(test)]
mod tests;

use crate::abort_signal::AbortSignal;
use num_complex::Complex64;

pub use basis::Pole;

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
    /// Take each entry's delay out before fitting it.
    pub extract_delay: bool,
    /// Make the model passive: always when the data is passive, within its
    /// tolerance, and otherwise only when the change keeps the model within
    /// its tolerance of the fit.
    pub enforce_passivity: bool,
}

impl Default for FitOptions {
    /// Spectre's `relerr` and `abserr`, the automatic order, delay
    /// extraction, and passivity enforced.
    fn default() -> Self {
        Self {
            relative_tolerance: 0.01,
            absolute_tolerance: 1e-4,
            order: None,
            extract_delay: true,
            enforce_passivity: true,
        }
    }
}

/// A fitted rational model in scaled frequency: entry `(k, j)` is
/// `e^{-s·τ_kj}·(Σ_n c_kj,n·φ_n(s/ω₀) + d_kj)`, with `φ_n` the real
/// partial-fraction basis of the poles ([`Pole`]).
#[derive(Debug, Clone, PartialEq)]
pub struct RationalModel {
    pub ports: usize,
    /// ω₀, in radians per second: every frequency is divided by it before
    /// the poles see it.
    pub omega_scale: f64,
    /// The common poles, in scaled frequency.
    pub poles: Vec<Pole>,
    /// Each entry's basis coefficients, entries by rows.
    pub coefficients: Vec<Vec<f64>>,
    /// Each entry's constant term, entries by rows.
    pub constant: Vec<f64>,
    /// Each entry's delay, in seconds, entries by rows.
    pub delays_s: Vec<f64>,
}

/// The realisation of a [`RationalModel`] for one input port `j`: states
/// `x_j` with `dx_j/dt = time_scale·(A·x_j + b·u_j)`, and output
/// `y_k = Σ_j (c_kj·x_j(t - τ_kj) + d_kj·u_j(t - τ_kj))`.
#[derive(Debug, Clone, PartialEq)]
pub struct StateSpace {
    pub time_scale: f64,
    pub a: Vec<Vec<f64>>,
    pub b: Vec<f64>,
    /// Output rows, entries by rows, each as long as `b`.
    pub c: Vec<Vec<f64>>,
    pub d: Vec<f64>,
    pub delays_s: Vec<f64>,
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
        self.coefficients
            .iter()
            .zip(&self.constant)
            .zip(&self.delays_s)
            .map(|((row, &d), &tau)| {
                let sum: Complex64 = basis.iter().zip(row).map(|(phi, c)| phi * c).sum();
                (sum + d) * (-s * tau).exp()
            })
            .collect()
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
            c: self.coefficients.clone(),
            d: self.constant.clone(),
            delays_s: self.delays_s.clone(),
        }
    }
}

/// How the model stands against passivity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModelPassivity {
    /// No singular value of the model reaches 1 at any frequency.
    Passive,
    /// The fit was not passive, and small residue changes made it so;
    /// `change` is the largest change at a sample, as a share of that
    /// sample's tolerance. It exceeds 1 only for passive data: a model of a
    /// passive network is made passive whatever the cost.
    Enforced { change: f64 },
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
    let problem = Problem::new(samples, options)?;
    match problem.fit_order(options, abort) {
        Ok((mut model, mut report)) => {
            report.passivity = passivity::settle(&problem, &mut model, options, abort)?;
            Ok((model, report))
        }
        Err(FitError::NotReached {
            mut model,
            mut report,
        }) => {
            report.passivity = passivity::settle(&problem, &mut model, options, abort)?;
            Err(FitError::NotReached { model, report })
        }
        Err(error) => Err(error),
    }
}

/// The scaled data the fit works on.
struct Problem {
    ports: usize,
    omega_scale: f64,
    /// Scaled sample frequencies, `s = j·ω/ω₀`.
    s: Vec<Complex64>,
    /// Each entry's samples with its delay taken out, entries by rows.
    responses: Vec<Vec<Complex64>>,
    /// Each sample's least-squares weight, the reciprocal of its tolerance.
    weights: Vec<Vec<f64>>,
    dc: Option<Vec<f64>>,
    /// Each entry's delay in scaled time.
    delays: Vec<f64>,
    /// Whether no sample's largest singular value exceeds 1 by more than
    /// the relative tolerance.
    passive_data: bool,
}

impl Problem {
    fn new(samples: &Samples<'_>, options: &FitOptions) -> Result<Self, FitError> {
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
        let mut delays = Vec::with_capacity(entries);
        for entry in 0..entries {
            let values: Vec<Complex64> = samples.matrices.iter().map(|m| m[entry]).collect();
            weights.push(
                values
                    .iter()
                    .map(|v| {
                        1.0 / (options.relative_tolerance * v.norm() + options.absolute_tolerance)
                    })
                    .collect(),
            );
            let tau = if options.extract_delay {
                delay::estimate(&omega, &values, options.absolute_tolerance)
            } else {
                0.0
            };
            responses.push(
                values
                    .iter()
                    .zip(&s)
                    .map(|(v, s)| v * (s * tau).exp())
                    .collect(),
            );
            delays.push(tau);
        }
        let limit = 1.0 + options.relative_tolerance;
        let passive_data = samples
            .matrices
            .iter()
            .all(|matrix| dense::top_singular(matrix, ports).value <= limit)
            && samples.dc.is_none_or(|dc| {
                let dc: Vec<Complex64> = dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
                dense::top_singular(&dc, ports).value <= limit
            });
        Ok(Self {
            ports,
            omega_scale,
            s,
            responses,
            weights,
            dc: samples.dc.map(<[f64]>::to_vec),
            delays,
            passive_data,
        })
    }

    fn sample_count(&self) -> usize {
        self.s.len()
    }

    /// The most poles the data supports: the relocation's unknowns per entry,
    /// two per pole and the constant, fewer than its equations, two per
    /// sample.
    fn largest_order(&self) -> usize {
        self.sample_count().saturating_sub(2)
    }

    /// The model the coefficients make, in seconds and scaled frequency.
    fn model(
        &self,
        poles: Vec<Pole>,
        coefficients: Vec<Vec<f64>>,
        constant: Vec<f64>,
    ) -> RationalModel {
        RationalModel {
            ports: self.ports,
            omega_scale: self.omega_scale,
            poles,
            coefficients,
            constant,
            delays_s: self
                .delays
                .iter()
                .map(|tau| tau / self.omega_scale)
                .collect(),
        }
    }

    /// The smallest model within tolerance, or the fixed order's model.
    fn fit_order(
        &self,
        options: &FitOptions,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        let largest = self.largest_order();
        if let Some(order) = options.order {
            let order = order.min(largest);
            if order == 0 {
                return self.identify(&[], abort);
            }
            let mut poles = self.starting_poles(order);
            return self.settle_poles(&mut poles, 10, abort);
        }
        // A constant first: an attenuator or a thru needs no poles.
        let (mut best_model, mut best_report) = self.identify(&[], abort)?;
        if best_report.worst_error <= 1.0 {
            return Ok((best_model, best_report));
        }
        if largest == 0 {
            return Err(FitError::NotReached {
                model: Box::new(best_model),
                report: Box::new(best_report),
            });
        }
        let mut poles = self.starting_poles(largest.min(2));
        // Each round's worst and root-mean-square errors.
        let mut history: Vec<(f64, f64)> = Vec::new();
        loop {
            let iterations = if history.is_empty() { 10 } else { 5 };
            let (model, report) = self.settle_poles(&mut poles, iterations, abort)?;
            let rms = report.rms_error;
            if report.worst_error < best_report.worst_error {
                best_model = model;
                best_report = report;
            }
            if best_report.worst_error <= 1.0 {
                return Ok((best_model, best_report));
            }
            history.push((best_report.worst_error, rms));
            let order = basis::order(&poles);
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
            if order >= largest || stalled {
                return Err(FitError::NotReached {
                    model: Box::new(best_model),
                    report: Box::new(best_report),
                });
            }
            // The order grows by half again each round, so a response that
            // needs many poles reaches them in a few rounds.
            let pairs = order / 2;
            let more = (pairs / 2).max(1).min((largest - order) / 2);
            if more == 0 {
                poles.push(Pole::Real(-self.lowest_omega()));
            } else {
                self.add_poles(&mut poles, &best_model, more);
            }
        }
    }

    /// Relocate `poles` up to `iterations` times, keeping the best model seen.
    fn settle_poles(
        &self,
        poles: &mut Vec<Pole>,
        iterations: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        let mut best = self.identify(poles, abort)?;
        for _ in 0..iterations {
            let moved = self.relocate(poles, abort)?;
            let change = pole_change(poles, &moved);
            *poles = moved;
            let candidate = self.identify(poles, abort)?;
            if candidate.1.worst_error < best.1.worst_error {
                best = candidate;
            }
            if change < 1e-6 || best.1.worst_error <= 1.0 {
                break;
            }
        }
        *poles = best.0.poles.clone();
        Ok(best)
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
                let fitted: Complex64 = basis
                    .iter()
                    .zip(&model.coefficients[entry])
                    .map(|(phi, c)| phi * c)
                    .sum::<Complex64>()
                    + model.constant[entry];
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
    /// poles.
    fn relocate(&self, poles: &[Pole], abort: &dyn AbortSignal) -> Result<Vec<Pole>, FitError> {
        use dense::Matrix;
        let order = basis::order(poles);
        let samples = self.sample_count();
        let width = order + 1;
        let rows = self.responses.len() * width + 1;
        let basis_rows = self.basis_rows(poles);
        let mut stacked = Matrix::zeros(rows, width);
        let mut energy = 0.0;
        for (entry, (response, weights)) in self.responses.iter().zip(&self.weights).enumerate() {
            poll(abort)?;
            let mut a = Matrix::zeros(2 * samples, 2 * width);
            for i in 0..samples {
                let w = weights[i];
                let f = response[i];
                for (n, phi) in basis_rows[i].iter().enumerate() {
                    let phi = phi * w;
                    a.set(i, n, phi.re);
                    a.set(samples + i, n, phi.im);
                    let g = -(f * phi);
                    a.set(i, width + n, g.re);
                    a.set(samples + i, width + n, g.im);
                }
                a.set(i, order, w);
                let g = -(f * w);
                a.set(i, width + order, g.re);
                a.set(samples + i, width + order, g.im);
                energy += (f * w).norm_sqr();
            }
            dense::householder(&mut a, None);
            for r in 0..width {
                for c in r..width {
                    stacked.set(entry * width + r, c, a.at(width + r, width + c));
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
        let solution = dense::least_squares(stacked.clone(), rhs);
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
            let refit = dense::least_squares(a, b);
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
            .collect())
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

    /// The residues and constants for fixed `poles`, by weighted least
    /// squares per entry, with the DC value held exactly when it is given;
    /// and how close the model comes.
    fn identify(
        &self,
        poles: &[Pole],
        abort: &dyn AbortSignal,
    ) -> Result<(RationalModel, FitReport), FitError> {
        use dense::Matrix;
        let order = basis::order(poles);
        let samples = self.sample_count();
        let basis_rows = self.basis_rows(poles);
        let mut at_dc = Vec::new();
        basis::evaluate(poles, Complex64::new(0.0, 0.0), &mut at_dc);
        let free_constant = self.dc.is_none();
        let width = order + usize::from(free_constant);
        let mut coefficients = Vec::with_capacity(self.responses.len());
        let mut constant = Vec::with_capacity(self.responses.len());
        for (entry, (response, weights)) in self.responses.iter().zip(&self.weights).enumerate() {
            poll(abort)?;
            let target_dc = self.dc.as_ref().map(|dc| dc[entry]);
            if width == 0 {
                coefficients.push(Vec::new());
                constant.push(target_dc.unwrap_or(0.0));
                continue;
            }
            let mut a = Matrix::zeros(2 * samples, width);
            let mut b = Matrix::zeros(2 * samples, 1);
            for i in 0..samples {
                let w = weights[i];
                for n in 0..order {
                    let phi = match target_dc {
                        Some(_) => basis_rows[i][n] - at_dc[n],
                        None => basis_rows[i][n],
                    } * w;
                    a.set(i, n, phi.re);
                    a.set(samples + i, n, phi.im);
                }
                if free_constant {
                    a.set(i, order, w);
                }
                let f = (response[i] - target_dc.unwrap_or(0.0)) * w;
                b.set(i, 0, f.re);
                b.set(samples + i, 0, f.im);
            }
            let x = dense::least_squares(a, b);
            let row: Vec<f64> = (0..order).map(|n| x.at(n, 0)).collect();
            let d = match target_dc {
                Some(dc) => {
                    dc - row
                        .iter()
                        .zip(&at_dc)
                        .map(|(c, phi)| c * phi.re)
                        .sum::<f64>()
                }
                None => x.at(order, 0),
            };
            coefficients.push(row);
            constant.push(d);
        }
        let model = self.model(poles.to_vec(), coefficients, constant);
        let report = self.assess(&model, &basis_rows);
        Ok((model, report))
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
            delay_extracted: self.delays.iter().any(|&tau| tau > 0.0),
        };
        let mut squares = 0.0;
        for (entry, response) in self.responses.iter().enumerate() {
            for (i, row) in basis_rows.iter().enumerate() {
                let fitted: Complex64 = row
                    .iter()
                    .zip(&model.coefficients[entry])
                    .map(|(phi, c)| phi * c)
                    .sum::<Complex64>()
                    + model.constant[entry];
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
