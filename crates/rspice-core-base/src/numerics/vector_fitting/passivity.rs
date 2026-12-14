//! Passivity of the fitted model: found by the Hamiltonian test, enforced by
//! small residue changes.
//!
//! **Finding.** A scattering model is passive when no singular value of
//! `S(jω)` exceeds 1 at any frequency. For a model without delays whose
//! constant term is itself passive, the frequencies where a singular value
//! crosses 1 are exactly the imaginary eigenvalues of its Hamiltonian matrix
//! (Grivet-Talocia 2004), out of band too. Every band between crossings is
//! then sampled at its middle, alongside the data's frequencies and a grid
//! that runs a decade past the band, and each band that exceeds 1 is reduced
//! to its peak. Each point is first tested by whether `1 − SᴴS` has a
//! Cholesky factor, far cheaper than finding its largest singular value,
//! which is found only where the test fails. The grid alone searches a model
//! still being changed; the Hamiltonian confirms one the grid passes. A
//! model with delays has no finite Hamiltonian; the grid, dense enough to
//! follow its delays, stands alone.
//!
//! **Enforcing.** For any unit vectors `u` and `v` and any frequency,
//! `Re(uᴴ·S·v)` is at most the largest singular value of `S` and is linear
//! in the residues, so `Re(uᴴ·S·v) ≤ 1 − margin` is a half-space, a cut,
//! that holds every model passive with that margin. Taken from a model's
//! singular vectors where it gains, a cut leaves that model out. A sample's
//! error, as a share of its tolerance, is linear in the residues too, so
//! `Re(ū·e) ≤ aim`, with `u` the direction of the error `e` where it misses
//! the aim, is a cut that holds every model within it. Each round cuts
//! every peak of gain in each direction over the bound, and the samples
//! either side of it in each direction that gains, and each sample that
//! misses the aim by most among its neighbours, and takes the residues
//! nearest the fit that keep every cut gathered so far: nearest over the
//! data's samples and the DC value, each measured against its own tolerance
//! so a small entry is not made to carry the change, and above the band,
//! where there is no data, against the bound itself. That least-squares
//! problem is solved through its dual, one non-negative multiplier per cut,
//! by the active-set method of Lawson and Hanson, each round starting from
//! the last round's multipliers. The rounds close in on the passive model
//! nearest the fit within its tolerance; what gain is left once it is under
//! the margin, or once the rounds stop gaining ground, is taken off by
//! scaling the whole response, which lowers every singular value at every
//! frequency alike.
//! Far above the band only the constant term is left, so one that could
//! exceed 1 there, with its delays turning its entries as they may, is first
//! replaced by the nearest that cannot, and the residues fitted again
//! around it.
//! A model of passive data is always made passive, as a model that gains
//! where its network cannot would let a time-domain run grow without bound;
//! where the residues cannot reach it within the tolerance, the fit is
//! tightened while the data can be followed more closely, and what accuracy
//! is left is reported. For data that is not passive the change
//! is kept only when it moves no sample by more than its tolerance: an
//! amplifier's file stays active.

use super::dense::{TopSingular, all_under, singular_triplets, solve_square, top_singular};
use super::*;

/// How far over 1 a singular value may read from rounding alone: a thru or a
/// lossless network sits at exactly 1.
const ROUNDING: f64 = 1e-9;

/// One band where the model's largest singular value exceeds 1, at its peak.
#[derive(Debug, Clone)]
struct Violation {
    /// Scaled frequency of the peak.
    omega: f64,
    top: TopSingular,
    /// The sampled frequencies either side of the peak.
    beside: [f64; 2],
}

/// Check `model`'s passivity and, when `options` asks, enforce it in place:
/// always for passive data, and otherwise only when the change stays within
/// the tolerance.
pub(super) fn settle(
    problem: &Problem,
    model: &mut RationalModel,
    options: &FitOptions,
    abort: &dyn AbortSignal,
) -> Result<ModelPassivity, FitError> {
    // The sampled grid first; the Hamiltonian, which finds every crossing
    // however narrow, only when the grid passes the model.
    let mut violations = find(problem, model, false, abort)?;
    if violations.is_empty() {
        violations = find(problem, model, true, abort)?;
    }
    let Some(worst) = violations
        .iter()
        .max_by(|a, b| a.top.value.total_cmp(&b.top.value))
        .cloned()
    else {
        return Ok(ModelPassivity::Passive);
    };
    let not_passive = |kept_out| ModelPassivity::NotPassive {
        worst_singular_value: worst.top.value,
        frequency_hz: worst.omega * model.omega_scale / std::f64::consts::TAU,
        kept_out,
    };
    if !options.enforce_passivity {
        return Ok(not_passive(false));
    }
    let mut candidate = model.clone();
    if !enforce(problem, &mut candidate, abort)? {
        return Ok(not_passive(true));
    }
    let change = change(problem, model, &candidate);
    if change > 1.0 && !problem.passive_data {
        return Ok(not_passive(true));
    }
    *model = candidate;
    Ok(ModelPassivity::Enforced { change })
}

/// The model's largest singular value at scaled frequency `omega`.
fn top_at(model: &RationalModel, omega: f64) -> TopSingular {
    let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
    top_singular(&matrix, model.ports)
}

/// Every band where the model is not passive, at its peak.
fn find(
    problem: &Problem,
    model: &RationalModel,
    hamiltonian: bool,
    abort: &dyn AbortSignal,
) -> Result<Vec<Violation>, FitError> {
    let mut points: Vec<f64> = problem.s.iter().map(|s| s.im).collect();
    let low = problem.lowest_omega();
    // A log grid from a decade under the band to a decade past the
    // furthest pole or the band, whichever is further.
    let furthest = model
        .poles
        .iter()
        .fold(1.0_f64, |m, p| m.max(p.value().norm()));
    let grid = (4 * problem.sample_count()).max(400);
    let (start, end) = ((low / 10.0).ln(), (10.0 * furthest).ln());
    points.extend((0..=grid).map(|i| (start + (end - start) * i as f64 / grid as f64).exp()));
    // A linear grid fine enough for the longest delay to turn an eighth of a
    // turn between points.
    let longest = model
        .delays_s
        .iter()
        .fold(0.0_f64, |m, tau| m.max(tau * model.omega_scale));
    if longest > 0.0 {
        let step = std::f64::consts::PI / (4.0 * longest);
        let count = (2.0 / step).ceil() as usize;
        points.extend((0..=count).map(|i| i as f64 * step));
    }
    points.push(0.0);
    // Far above the band only the constant term is left.
    points.push(1e6);
    let crossings = if hamiltonian {
        hamiltonian_crossings(model, abort)?
    } else {
        None
    };
    if let Some(crossings) = crossings {
        let mut sorted = crossings;
        sorted.sort_by(f64::total_cmp);
        let mut previous = 0.0;
        for &crossing in &sorted {
            points.push(crossing);
            points.push(0.5 * (previous + crossing));
            previous = crossing;
        }
        points.push(previous * 1.5 + 1e-3);
    }
    points.retain(|w| w.is_finite() && *w >= 0.0);
    points.sort_by(f64::total_cmp);
    points.dedup_by(|a, b| (*a - *b).abs() <= 1e-14 * a.abs().max(1.0));
    // Every point is tested; the largest singular value is found only where
    // the model gains and beside it.
    let mut gaining = Vec::with_capacity(points.len());
    for (i, &omega) in points.iter().enumerate() {
        if i % 64 == 0 {
            poll(abort)?;
        }
        let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
        gaining.push(!all_under(&matrix, model.ports, 1.0 + ROUNDING));
    }
    let mut values = vec![f64::NEG_INFINITY; points.len()];
    for i in 0..points.len() {
        if gaining[i.saturating_sub(1)..=(i + 1).min(points.len() - 1)]
            .iter()
            .any(|&g| g)
        {
            values[i] = top_at(model, points[i]).value;
        }
    }
    let mut violations: Vec<Violation> = Vec::new();
    for i in 0..points.len() {
        let here = values[i];
        if !gaining[i] || here <= 1.0 + ROUNDING {
            continue;
        }
        let left = if i > 0 {
            values[i - 1]
        } else {
            f64::NEG_INFINITY
        };
        let right = values.get(i + 1).copied().unwrap_or(f64::NEG_INFINITY);
        if here < left || here < right {
            continue;
        }
        let lo = if i > 0 { points[i - 1] } else { points[i] };
        let hi = points.get(i + 1).copied().unwrap_or(points[i]);
        let omega = refine_peak(model, lo, points[i], hi);
        let top = top_at(model, omega);
        let top = if top.value >= here {
            top
        } else {
            top_at(model, points[i])
        };
        let omega = if top.value >= here { omega } else { points[i] };
        if violations
            .iter()
            .any(|v| (v.omega - omega).abs() <= 1e-9 * omega.max(1e-9))
        {
            continue;
        }
        violations.push(Violation {
            omega,
            top,
            beside: [lo, hi],
        });
    }
    Ok(violations)
}

/// The peak of the largest singular value between `lo` and `hi`, by golden
/// section from `mid`.
fn refine_peak(model: &RationalModel, mut lo: f64, mid: f64, mut hi: f64) -> f64 {
    if hi <= lo {
        return mid;
    }
    let ratio = (5.0_f64.sqrt() - 1.0) / 2.0;
    let mut x1 = hi - ratio * (hi - lo);
    let mut x2 = lo + ratio * (hi - lo);
    let mut f1 = top_at(model, x1).value;
    let mut f2 = top_at(model, x2).value;
    for _ in 0..60 {
        if (hi - lo) <= 1e-12 * hi.max(1e-12) {
            break;
        }
        if f1 < f2 {
            lo = x1;
            x1 = x2;
            f1 = f2;
            x2 = lo + ratio * (hi - lo);
            f2 = top_at(model, x2).value;
        } else {
            hi = x2;
            x2 = x1;
            f2 = f1;
            x1 = hi - ratio * (hi - lo);
            f1 = top_at(model, x1).value;
        }
    }
    0.5 * (lo + hi)
}

/// The scaled frequencies where a singular value of the model crosses 1,
/// from the imaginary eigenvalues of its Hamiltonian matrix; `None` when the
/// test does not apply (delays, or a constant term that is not passive).
fn hamiltonian_crossings(
    model: &RationalModel,
    abort: &dyn AbortSignal,
) -> Result<Option<Vec<f64>>, FitError> {
    if model.delays_s.iter().any(|&tau| tau > 0.0) || model.poles.is_empty() {
        return Ok(None);
    }
    let ports = model.ports;
    let d_complex: Vec<Complex64> = model
        .constant
        .iter()
        .map(|&d| Complex64::new(d, 0.0))
        .collect();
    if top_singular(&d_complex, ports).value >= 1.0 {
        return Ok(None);
    }
    let (a_p, b_p) = basis::realisation(&model.poles);
    let width = b_p.len();
    let n = ports * width;
    let d = |k: usize, j: usize| model.constant[k * ports + j];
    let c = |k: usize, state: usize| model.coefficients[k * ports + state / width][state % width];
    let b = |state: usize, j: usize| {
        if state / width == j {
            b_p[state % width]
        } else {
            0.0
        }
    };
    let identity = |i: usize, j: usize| if i == j { 1.0 } else { 0.0 };
    // R = DᵀD - I and Q = DDᵀ - I, both negative definite here.
    let r: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..ports)
                .map(|j| (0..ports).map(|k| d(k, i) * d(k, j)).sum::<f64>() - identity(i, j))
                .collect()
        })
        .collect();
    let q: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..ports)
                .map(|j| (0..ports).map(|k| d(i, k) * d(j, k)).sum::<f64>() - identity(i, j))
                .collect()
        })
        .collect();
    let eye: Vec<Vec<f64>> = (0..ports)
        .map(|i| (0..ports).map(|j| identity(i, j)).collect())
        .collect();
    let (Some(r_inv), Some(q_inv)) = (solve_square(r, eye.clone()), solve_square(q, eye)) else {
        return Ok(None);
    };
    poll(abort)?;
    // R⁻¹·Bᵀ and R⁻¹·Dᵀ·C, ports × states.
    let r_inv_bt: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| r_inv[i][m] * b(state, m)).sum())
                .collect()
        })
        .collect();
    let dt_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|k| d(k, i) * c(k, state)).sum())
                .collect()
        })
        .collect();
    let r_inv_dt_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| r_inv[i][m] * dt_c[m][state]).sum())
                .collect()
        })
        .collect();
    let q_inv_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| q_inv[i][m] * c(m, state)).sum())
                .collect()
        })
        .collect();
    let d_r_inv_bt: Vec<Vec<f64>> = (0..ports)
        .map(|k| {
            (0..n)
                .map(|state| (0..ports).map(|i| d(k, i) * r_inv_bt[i][state]).sum())
                .collect()
        })
        .collect();
    poll(abort)?;
    let mut m = vec![vec![0.0; 2 * n]; 2 * n];
    for row in 0..n {
        let block = row / width;
        let local = row % width;
        for col in 0..n {
            let a = if col / width == block {
                a_p[local][col % width]
            } else {
                0.0
            };
            let a_t = if col / width == block {
                a_p[col % width][local]
            } else {
                0.0
            };
            // B·X has row `row` equal to b_p[local]·X[block].
            m[row][col] = a - b_p[local] * r_inv_dt_c[block][col];
            m[row][n + col] = -b_p[local] * r_inv_bt[block][col];
            let ct = |y: &Vec<Vec<f64>>| (0..ports).map(|k| c(k, row) * y[k][col]).sum::<f64>();
            m[n + row][col] = ct(&q_inv_c);
            m[n + row][n + col] = -a_t + ct(&d_r_inv_bt);
        }
    }
    let eigenvalues = eigenvalues(&m, abort)?;
    Ok(Some(
        eigenvalues
            .into_iter()
            .filter(|lambda| lambda.im > 0.0 && lambda.re.abs() <= 1e-4 * lambda.norm().max(1e-3))
            .map(|lambda| lambda.im)
            .collect(),
    ))
}

/// Enforce passivity on `model` in place; whether it became passive.
fn enforce(
    problem: &Problem,
    model: &mut RationalModel,
    abort: &dyn AbortSignal,
) -> Result<bool, FitError> {
    // Far above the band the model is its constant term, which no residue
    // reaches. One that could gain there is replaced first, and the residues
    // fitted again around it.
    if let Some(constant) = bounded_constant(model, problem.margin) {
        *model = problem
            .identify_with_constant(&model.poles, &constant, abort)?
            .0;
    }
    if model.order() == 0 {
        return Ok(find(problem, model, true, abort)?.is_empty());
    }
    let Some(metrics) = metrics(problem, model) else {
        return Ok(false);
    };
    let mut closing = Closing {
        fitted: model.coefficients.clone(),
        metrics,
        cuts: Cuts::default(),
        multipliers: Vec::new(),
    };
    closing.close_in(problem, model, abort)
}

/// The rounds that close in on the passive model nearest a fit.
struct Closing {
    /// The fit's residues, entries by rows.
    fitted: Vec<Vec<f64>>,
    /// Each entry's inverse metric.
    metrics: Vec<Vec<Vec<f64>>>,
    cuts: Cuts,
    /// The last round's multipliers, from which the next round's search
    /// starts: its cuts are the last round's and more.
    multipliers: Vec<f64>,
}

impl Closing {
    /// Bring `model`, whose residues are the fit's, to the passive model
    /// nearest the fit within its tolerance; whether it became passive.
    fn close_in(
        &mut self,
        problem: &Problem,
        model: &mut RationalModel,
        abort: &dyn AbortSignal,
    ) -> Result<bool, FitError> {
        let delays: Vec<f64> = model
            .delays_s
            .iter()
            .map(|tau| tau * model.omega_scale)
            .collect();
        let accuracy = Accuracy::new(problem, model);
        // Each round's worst excess over 1, and its worst miss over the aim.
        let mut gains: Vec<f64> = Vec::new();
        let mut misses: Vec<f64> = Vec::new();
        // The best round: one that met the aim if any did, then the least
        // gain.
        let mut best: Option<(RationalModel, bool, f64)> = None;
        loop {
            poll(abort)?;
            // Rounds search the sampled grid; the Hamiltonian, which finds
            // every crossing however narrow, only confirms a model the grid
            // passes.
            let mut violations = find(problem, model, false, abort)?;
            if violations.is_empty() {
                violations = find(problem, model, true, abort)?;
            }
            let peaks = accuracy.peaks(model);
            if violations.is_empty() && peaks.is_empty() {
                return Ok(true);
            }
            let gain = violations
                .iter()
                .map(|v| v.top.value - 1.0)
                .fold(0.0_f64, f64::max);
            let miss = peaks
                .iter()
                .map(|peak| peak.miss - accuracy.aim)
                .fold(0.0_f64, f64::max);
            gains.push(gain);
            misses.push(miss);
            let met = miss <= 0.0;
            if best.as_ref().is_none_or(|&(_, was_met, least)| {
                (met && !was_met) || (met == was_met && gain < least)
            }) {
                best = Some((model.clone(), met, gain));
            }
            // What gain is left once it is under the margin with the aim
            // met, or once the cuts gain no more ground, each round's peaks
            // rising again between them, is taken off by scaling the whole
            // response, which lowers every singular value at every frequency
            // by the same share. Under the margin, that moves no sample by
            // more than the room the aim leaves.
            let settled = |history: &[f64]| {
                history.last().is_some_and(|&last| last <= 0.0) || stalled(history)
            };
            if (gain <= problem.margin && met) || (settled(&gains) && settled(&misses)) {
                let (mut scaled, _, _) = best.expect("a round was kept");
                let peak = find(problem, &scaled, true, abort)?
                    .iter()
                    .map(|v| v.top.value)
                    .fold(0.0_f64, f64::max);
                if peak > 1.0 {
                    let share = (1.0 - problem.margin) / peak;
                    scaled
                        .coefficients
                        .iter_mut()
                        .flatten()
                        .for_each(|c| *c *= share);
                    scaled.constant.iter_mut().for_each(|d| *d *= share);
                }
                *model = scaled;
                return Ok(find(problem, model, true, abort)?.is_empty());
            }
            // Each peak is cut in every direction over the bound, and the
            // samples either side of it in every direction that gains, as a
            // peak pushed down at one frequency tends to reappear beside it.
            // Each sample that misses the aim most among its neighbours is
            // cut in the direction of its miss.
            let mut beside: Vec<f64> = violations.iter().flat_map(|v| v.beside).collect();
            beside.sort_by(f64::total_cmp);
            beside.dedup();
            for violation in &violations {
                let bound = 1.0 - problem.margin;
                self.cuts.add(
                    problem,
                    model,
                    violation.omega,
                    bound,
                    &self.metrics,
                    &delays,
                );
            }
            for omega in beside {
                self.cuts.add(
                    problem,
                    model,
                    omega,
                    1.0 + ROUNDING,
                    &self.metrics,
                    &delays,
                );
            }
            for peak in &peaks {
                let (row, constant) = accuracy.cut(model, peak);
                self.cuts
                    .add_row(peak.entry, row, accuracy.aim - constant, &self.metrics);
            }
            // The least change from the fit, in the metric, that keeps every
            // cut.
            let limits: Vec<f64> = self
                .cuts
                .gradients
                .iter()
                .zip(&self.cuts.bounds)
                .map(|(gradient, bound)| bound - dot(gradient, &self.fitted))
                .collect();
            let Some(lambda) = nonnegative_quadratic(&self.cuts.system, &limits, &self.multipliers)
            else {
                return Ok(false);
            };
            model.coefficients.clone_from(&self.fitted);
            for (&weight, scaled) in lambda.iter().zip(&self.cuts.scaled) {
                if weight == 0.0 {
                    continue;
                }
                for (row, scaled) in model.coefficients.iter_mut().zip(scaled) {
                    for (value, scaled) in row.iter_mut().zip(scaled) {
                        *value -= weight * scaled;
                    }
                }
            }
            if model.coefficients.iter().flatten().any(|c| !c.is_finite()) {
                return Ok(false);
            }
            self.multipliers = lambda;
        }
    }
}

/// How far a model being made passive is from the data, as a share of each
/// sample's tolerance, and the cuts that hold it to the aim.
struct Accuracy<'a> {
    problem: &'a Problem,
    /// The basis at each sample.
    rows: Vec<Vec<Complex64>>,
    /// The basis at DC, real there.
    at_dc: Vec<f64>,
    /// The share of its tolerance no sample may miss by. The scaling that
    /// takes off a gain under the margin moves a unit response by twice the
    /// margin at most, a fifth of its tolerance, and this leaves room for
    /// it.
    aim: f64,
}

/// A sample, or the DC value, that misses the aim.
struct Miss {
    entry: usize,
    /// The sample, or `None` for the DC value.
    sample: Option<usize>,
    /// Its miss as a share of its tolerance.
    miss: f64,
}

impl<'a> Accuracy<'a> {
    fn new(problem: &'a Problem, model: &RationalModel) -> Self {
        let mut at_dc = Vec::new();
        basis::evaluate(&model.poles, Complex64::new(0.0, 0.0), &mut at_dc);
        Self {
            problem,
            rows: problem.basis_rows(&model.poles),
            at_dc: at_dc.iter().map(|value| value.re).collect(),
            aim: 1.0 - 2.0 * MARGIN,
        }
    }

    /// Entry `entry`'s weighted error at `sample`, or at DC.
    fn error(&self, model: &RationalModel, entry: usize, sample: Option<usize>) -> Complex64 {
        let coefficients = &model.coefficients[entry];
        match sample {
            Some(i) => {
                let value: Complex64 = self.rows[i]
                    .iter()
                    .zip(coefficients)
                    .map(|(phi, c)| phi * c)
                    .sum::<Complex64>()
                    + model.constant[entry];
                (value - self.problem.responses[entry][i]) * self.problem.weights[entry][i]
            }
            None => {
                let dc = self.problem.dc.as_ref().map_or(0.0, |dc| dc[entry]);
                let value: f64 = self
                    .at_dc
                    .iter()
                    .zip(coefficients)
                    .map(|(phi, c)| phi * c)
                    .sum::<f64>()
                    + model.constant[entry];
                Complex64::new((value - dc) * self.problem.dc_weights[entry], 0.0)
            }
        }
    }

    /// Each entry's samples that miss the aim by most among their
    /// neighbours, and its DC value when that misses it.
    fn peaks(&self, model: &RationalModel) -> Vec<Miss> {
        let mut peaks = Vec::new();
        let samples = self.rows.len();
        for entry in 0..model.coefficients.len() {
            let misses: Vec<f64> = (0..samples)
                .map(|i| self.error(model, entry, Some(i)).norm())
                .collect();
            for (i, &miss) in misses.iter().enumerate() {
                let before = if i > 0 { misses[i - 1] } else { 0.0 };
                let after = misses.get(i + 1).copied().unwrap_or(0.0);
                if miss > self.aim + ROUNDING && miss >= before && miss > after {
                    peaks.push(Miss {
                        entry,
                        sample: Some(i),
                        miss,
                    });
                }
            }
            if !self.problem.dc_weights.is_empty() {
                let miss = self.error(model, entry, None).norm();
                if miss > self.aim + ROUNDING {
                    peaks.push(Miss {
                        entry,
                        sample: None,
                        miss,
                    });
                }
            }
        }
        peaks
    }

    /// The cut that holds `peak`'s error in the direction it misses to the
    /// aim: its gradient over the entry's residues, and the share of the
    /// error that does not depend on them.
    fn cut(&self, model: &RationalModel, peak: &Miss) -> (Vec<f64>, f64) {
        let error = self.error(model, peak.entry, peak.sample);
        let toward = error.conj() / error.norm();
        let entry = peak.entry;
        match peak.sample {
            Some(i) => {
                let weight = self.problem.weights[entry][i];
                let row = self.rows[i]
                    .iter()
                    .map(|phi| (toward * phi * weight).re)
                    .collect();
                let fixed =
                    (toward * (model.constant[entry] - self.problem.responses[entry][i]) * weight)
                        .re;
                (row, fixed)
            }
            None => {
                let weight = self.problem.dc_weights[entry];
                let dc = self.problem.dc.as_ref().map_or(0.0, |dc| dc[entry]);
                let row = self
                    .at_dc
                    .iter()
                    .map(|phi| toward.re * phi * weight)
                    .collect();
                (row, toward.re * (model.constant[entry] - dc) * weight)
            }
        }
    }
}

/// Half-spaces of residues every passive model lies in. For unit vectors
/// `u` and `v` and any frequency, `Re(uᴴ·S·v)` is at most the largest
/// singular value of `S`, and it is linear in the residues; so `Re(uᴴ·S·v) ≤
/// 1 - margin` holds for every model passive with that margin. Taken from a
/// model's singular vectors where it gains, the cut leaves that model out
/// and keeps every passive one, and the cuts gathered round by round close
/// in on the passive models nearest the fit.
#[derive(Default)]
struct Cuts {
    /// Each cut's coefficients against the residues, entries by rows.
    gradients: Vec<Vec<Vec<f64>>>,
    /// Each cut's gradient through the metric, `P_e·a_e`.
    scaled: Vec<Vec<Vec<f64>>>,
    /// Each cut's bound on `aᵀ·c`.
    bounds: Vec<f64>,
    /// `H_ml = Σ_e a_meᵀ·P_e·a_le`.
    system: Vec<Vec<f64>>,
}

impl Cuts {
    /// Add a cut for each singular value of `model` over `floor` at scaled
    /// frequency `omega`, or for the largest when none is.
    fn add(
        &mut self,
        problem: &Problem,
        model: &RationalModel,
        omega: f64,
        floor: f64,
        metrics: &[Vec<Vec<f64>>],
        delays: &[f64],
    ) {
        let ports = model.ports;
        let s = Complex64::new(0.0, omega);
        let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
        let mut triplets = singular_triplets(&matrix, ports, floor);
        if triplets.is_empty() {
            triplets.push(top_singular(&matrix, ports));
        }
        let mut basis = Vec::new();
        basis::evaluate(&model.poles, s, &mut basis);
        for triplet in triplets {
            let mut gradient = Vec::with_capacity(ports * ports);
            let mut constant = 0.0;
            for k in 0..ports {
                for j in 0..ports {
                    let entry = k * ports + j;
                    let factor =
                        triplet.left[k].conj() * triplet.right[j] * (-s * delays[entry]).exp();
                    constant += (factor * model.constant[entry]).re;
                    gradient.push(
                        basis
                            .iter()
                            .map(|phi| (factor * phi).re)
                            .collect::<Vec<f64>>(),
                    );
                }
            }
            self.push(gradient, (1.0 - problem.margin) - constant, metrics);
        }
    }

    /// Add the cut `row·c ≤ bound` on entry `entry`'s residues `c`.
    fn add_row(&mut self, entry: usize, row: Vec<f64>, bound: f64, metrics: &[Vec<Vec<f64>>]) {
        let mut gradient = vec![Vec::new(); metrics.len()];
        gradient[entry] = row;
        self.push(gradient, bound, metrics);
    }

    /// Add the cut `Σ_e gradient_e·c_e ≤ bound`.
    fn push(&mut self, gradient: Vec<Vec<f64>>, bound: f64, metrics: &[Vec<Vec<f64>>]) {
        let scaled = through(&gradient, metrics);
        let row: Vec<f64> = self
            .gradients
            .iter()
            .map(|other| dot(other, &scaled))
            .collect();
        for (existing, value) in self.system.iter_mut().zip(&row) {
            existing.push(*value);
        }
        let mut last = row;
        last.push(dot(&gradient, &scaled));
        self.system.push(last);
        self.gradients.push(gradient);
        self.scaled.push(scaled);
        self.bounds.push(bound);
    }
}

/// Each entry's row of `gradient` through its metric, `P_e·a_e`; an empty
/// row, which stands for zeros, stays empty.
fn through(gradient: &[Vec<f64>], metrics: &[Vec<Vec<f64>>]) -> Vec<Vec<f64>> {
    gradient
        .iter()
        .zip(metrics)
        .map(|(a, metric)| {
            if a.is_empty() {
                return Vec::new();
            }
            metric
                .iter()
                .map(|row| row.iter().zip(a).map(|(m, x)| m * x).sum())
                .collect()
        })
        .collect()
}

/// `Σ_e a_e·b_e` over entries of residue rows, an empty row standing for
/// zeros.
fn dot(a: &[Vec<f64>], b: &[Vec<f64>]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>())
        .sum()
}

/// The `λ ≥ 0` minimising `½λᵀHλ + λᵀt` for a positive semidefinite `H`,
/// by the active-set method of Lawson and Hanson: the multiplier whose
/// gradient falls fastest is freed, the free ones solved for, and any that
/// would turn negative held at zero, until no gradient falls. A multiplier
/// whose constraint lies, to rounding, in the span of those already free is
/// left at zero. `None` when a free system is singular. The search starts
/// from `start`, the solution of the problem before its last constraints
/// were added, whose multipliers stand as they were.
fn nonnegative_quadratic(h: &[Vec<f64>], t: &[f64], start: &[f64]) -> Option<Vec<f64>> {
    let m = t.len();
    let mut lambda: Vec<f64> = (0..m)
        .map(|i| start.get(i).copied().unwrap_or(0.0).max(0.0))
        .collect();
    let mut free: Vec<bool> = lambda.iter().map(|&l| l > 0.0).collect();
    // Multipliers whose constraint lies, to rounding, in the span of those
    // already free: the residues cannot meet it on its own, and solving for
    // it would only amplify rounding.
    let mut dependent = vec![false; m];
    let largest = (0..m).map(|i| h[i][i]).fold(0.0_f64, f64::max);
    let objective = |lambda: &[f64]| -> f64 {
        (0..m)
            .map(|i| lambda[i] * (0.5 * (0..m).map(|j| h[i][j] * lambda[j]).sum::<f64>() + t[i]))
            .sum()
    };
    let mut value = objective(&lambda);
    loop {
        let gradient: Vec<f64> = (0..m)
            .map(|i| (0..m).map(|j| h[i][j] * lambda[j]).sum::<f64>() + t[i])
            .collect();
        let Some(entering) = (0..m)
            .filter(|&i| !free[i] && !dependent[i] && gradient[i] < 0.0)
            .min_by(|&a, &b| gradient[a].total_cmp(&gradient[b]))
        else {
            return Some(lambda);
        };
        let held: Vec<usize> = (0..m).filter(|&i| free[i]).collect();
        let pivot = if held.is_empty() {
            h[entering][entering]
        } else {
            let system = held
                .iter()
                .map(|&i| held.iter().map(|&j| h[i][j]).collect())
                .collect();
            let column = held.iter().map(|&i| vec![h[i][entering]]).collect();
            let x = solve_square(system, column)?;
            h[entering][entering]
                - held
                    .iter()
                    .zip(&x)
                    .map(|(&i, x)| h[entering][i] * x[0])
                    .sum::<f64>()
        };
        let floor = f64::EPSILON.sqrt() * h[entering][entering].max(f64::EPSILON * largest);
        if pivot.is_nan() || pivot <= floor {
            dependent[entering] = true;
            continue;
        }
        free[entering] = true;
        loop {
            let index: Vec<usize> = (0..m).filter(|&i| free[i]).collect();
            let system: Vec<Vec<f64>> = index
                .iter()
                .map(|&i| index.iter().map(|&j| h[i][j]).collect())
                .collect();
            let rhs: Vec<Vec<f64>> = index.iter().map(|&i| vec![-t[i]]).collect();
            let z = solve_square(system, rhs)?;
            if z.iter().all(|z| z[0] > 0.0) {
                for (k, &i) in index.iter().enumerate() {
                    lambda[i] = z[k][0];
                }
                break;
            }
            // Move toward the solution until the first multiplier reaches
            // zero, and hold it there.
            let mut share = 1.0_f64;
            let mut first = index[0];
            for (k, &i) in index.iter().enumerate() {
                if z[k][0] <= 0.0 {
                    let reach = lambda[i] / (lambda[i] - z[k][0]);
                    if reach < share {
                        share = reach;
                        first = i;
                    }
                }
            }
            for (k, &i) in index.iter().enumerate() {
                lambda[i] += share * (z[k][0] - lambda[i]);
            }
            lambda[first] = 0.0;
            for &i in &index {
                if lambda[i] <= 0.0 {
                    lambda[i] = 0.0;
                    free[i] = false;
                }
            }
            if !free.iter().any(|&f| f) {
                break;
            }
        }
        // Each freed multiplier lowers the objective; one that does not has
        // met rounding.
        let next = objective(&lambda);
        if next.is_nan() || next >= value {
            return Some(lambda);
        }
        value = next;
    }
}

/// Whether the last four rounds have not taken a tenth off the least worst
/// excess of the rounds before them: the residues cannot reach what is
/// left. The excess need not fall every round, as each round's cuts can
/// move the gain to a frequency not yet cut.
fn stalled(history: &[f64]) -> bool {
    let split = history.len().saturating_sub(4);
    split > 0 && {
        let least = |rounds: &[f64]| rounds.iter().copied().fold(f64::INFINITY, f64::min);
        least(&history[split..]) > 0.9 * least(&history[..split])
    }
}

/// A constant term for `model` that cannot gain far above the band, or
/// `None` when its own cannot: the nearest to its own whose singular values
/// are under 1, or with delays, which turn each entry independently, its
/// own brought under 1 together.
pub(super) fn bounded_constant(model: &RationalModel, margin: f64) -> Option<Vec<f64>> {
    let delayed = model.delays_s.iter().any(|&tau| tau > 0.0);
    let bound = high_frequency_bound(&model.constant, model.ports, delayed);
    if bound <= 1.0 + ROUNDING {
        return None;
    }
    if delayed {
        return Some(
            model
                .constant
                .iter()
                .map(|d| d * (1.0 - margin) / bound)
                .collect(),
        );
    }
    let matrix: Vec<Complex64> = model
        .constant
        .iter()
        .map(|&d| Complex64::new(d, 0.0))
        .collect();
    // A real matrix's singular vectors share one phase, so the clipped
    // matrix is real.
    Some(
        clip_singular_values(&matrix, model.ports, 1.0 - margin)
            .into_iter()
            .map(|value| value.re)
            .collect(),
    )
}

/// The largest singular value the constant term `constant` can reach far
/// above the band: its own, or with delays, which turn each entry
/// independently, that of its magnitudes.
fn high_frequency_bound(constant: &[f64], ports: usize, delayed: bool) -> f64 {
    let matrix: Vec<Complex64> = constant
        .iter()
        .map(|&d| Complex64::new(if delayed { d.abs() } else { d }, 0.0))
        .collect();
    top_singular(&matrix, ports).value
}

/// Each entry's inverse metric for a residue change `δ`: the change's energy
/// over the data's samples, each weighted by its tolerance,
/// `G_e = Σ w²·Re(φφᴴ)`.
fn metrics(problem: &Problem, model: &RationalModel) -> Option<Vec<Vec<Vec<f64>>>> {
    let order = model.order();
    let basis_rows = problem.basis_rows(&model.poles);
    let mut at_dc = Vec::new();
    basis::evaluate(&model.poles, Complex64::new(0.0, 0.0), &mut at_dc);
    let eye: Vec<Vec<f64>> = (0..order)
        .map(|i| (0..order).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
        .collect();
    // Above the band there is no data to keep, only passivity: a log grid up
    // to a decade past the furthest pole, as many points as the band has
    // samples, where a change counts against the bound itself, a change of
    // 1 as much as one tolerance at a sample. Without it, changes the band
    // barely sees would be free, and the least change could swing without
    // limit outside the band.
    let hold = 1.0;
    let furthest = model
        .poles
        .iter()
        .fold(1.0_f64, |m, p| m.max(p.value().norm()));
    let count = problem.sample_count().max(1);
    let beyond: Vec<Vec<Complex64>> = (1..=count)
        .map(|i| {
            let omega = ((10.0 * furthest).ln() * i as f64 / count as f64).exp();
            let mut row = Vec::new();
            basis::evaluate(&model.poles, Complex64::new(0.0, omega), &mut row);
            row
        })
        .collect();
    let mut metrics = Vec::with_capacity(problem.weights.len());
    for (entry, weights) in problem.weights.iter().enumerate() {
        let mut gram = vec![vec![0.0; order]; order];
        // The DC value counts as a sample: the fit keeps it exactly, but a
        // model passive with room to spare can need it a little lower.
        let rows = basis_rows
            .iter()
            .zip(weights.iter().copied())
            .chain(problem.dc_weights.get(entry).map(|&w| (&at_dc, w)))
            .chain(beyond.iter().map(|row| (row, hold)));
        for (row, w) in rows {
            let w2 = w * w;
            for (i, gi) in gram.iter_mut().enumerate() {
                for (j, g) in gi.iter_mut().enumerate() {
                    *g += w2 * (row[i] * row[j].conj()).re;
                }
            }
        }
        let trace: f64 = (0..order).map(|i| gram[i][i]).sum();
        for (i, row) in gram.iter_mut().enumerate() {
            row[i] += 1e-9 * trace / order as f64 + f64::MIN_POSITIVE;
        }
        metrics.push(solve_square(gram, eye.clone())?);
    }
    Some(metrics)
}

/// The largest change between two models at the data's samples, as a share
/// of each sample's tolerance.
fn change(problem: &Problem, before: &RationalModel, after: &RationalModel) -> f64 {
    let mut worst = 0.0_f64;
    for (i, s) in problem.s.iter().enumerate() {
        let s = s * before.omega_scale;
        let old = before.evaluate(s);
        let new = after.evaluate(s);
        for (entry, (a, b)) in old.iter().zip(&new).enumerate() {
            worst = worst.max((a - b).norm() * problem.weights[entry][i]);
        }
    }
    worst
}

#[cfg(test)]
pub(super) mod tests_support {
    use super::*;

    /// The Hamiltonian's crossing frequencies of `model`.
    pub fn crossings(model: &RationalModel) -> Vec<f64> {
        hamiltonian_crossings(model, &crate::abort_signal::NoAbort)
            .unwrap()
            .unwrap_or_default()
    }
}
