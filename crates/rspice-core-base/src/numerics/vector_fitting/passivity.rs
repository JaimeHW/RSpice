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
//! to its peak. A model with delays has no finite Hamiltonian; the grid,
//! dense enough to follow its delays, stands alone.
//!
//! **Enforcing.** At each peak the largest singular value moves, to first
//! order, by `Re(uᴴ·ΔS·v)` for its singular vectors. The residue change that
//! brings every peak just under 1 while changing the response least over the
//! data's band, each sample measured against its own tolerance so a small
//! entry is not made to carry the change, and that keeps a given DC value
//! exactly, is a small constrained least-squares problem, solved in closed
//! form; it is repeated until no band is left or the peaks stop falling.
//! A model of passive data is always made passive, at whatever cost to its
//! accuracy, as a model that gains where its network cannot would let a
//! time-domain run grow without bound. For data that is not passive the
//! change is kept only when it moves no sample by more than its tolerance:
//! an amplifier's file stays active.

use super::dense::{TopSingular, solve_square, top_singular};
use super::*;

/// How far under 1 enforcement brings each peak.
const MARGIN: f64 = 1e-3;

/// How far over 1 a singular value may read from rounding alone: a thru or a
/// lossless network sits at exactly 1.
const ROUNDING: f64 = 1e-9;

/// One band where the model's largest singular value exceeds 1, at its peak.
#[derive(Debug, Clone)]
struct Violation {
    /// Scaled frequency of the peak.
    omega: f64,
    top: TopSingular,
}

/// Check `model`'s passivity and, when `options` asks and the change stays
/// within tolerance, enforce it in place.
pub(super) fn settle(
    problem: &Problem,
    model: &mut RationalModel,
    options: &FitOptions,
    abort: &dyn AbortSignal,
) -> Result<ModelPassivity, FitError> {
    let violations = find(problem, model, abort)?;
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
    abort: &dyn AbortSignal,
) -> Result<Vec<Violation>, FitError> {
    let mut points: Vec<f64> = problem.s.iter().map(|s| s.im).collect();
    let low = problem.lowest_omega();
    // A log grid from a decade under the band to a decade over it.
    let grid = (4 * problem.sample_count()).max(400);
    let (start, end) = ((low / 10.0).ln(), 10.0_f64.ln());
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
    if let Some(crossings) = hamiltonian_crossings(model, abort)? {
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
    let mut values = Vec::with_capacity(points.len());
    for (i, &omega) in points.iter().enumerate() {
        if i % 64 == 0 {
            poll(abort)?;
        }
        values.push(top_at(model, omega).value);
    }
    let mut violations: Vec<Violation> = Vec::new();
    for i in 0..points.len() {
        let here = values[i];
        if here <= 1.0 + ROUNDING {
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
        violations.push(Violation { omega, top });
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
    let ports = model.ports;
    // A constant term that is not passive is scaled under 1 first: above
    // the band nothing else is left.
    let d_complex: Vec<Complex64> = model
        .constant
        .iter()
        .map(|&d| Complex64::new(d, 0.0))
        .collect();
    let d_top = top_singular(&d_complex, ports).value;
    if d_top >= 1.0 - MARGIN {
        let factor = (1.0 - MARGIN) / d_top;
        for d in &mut model.constant {
            *d *= factor;
        }
    }
    let order = model.order();
    if order == 0 {
        return Ok(find(problem, model, abort)?.is_empty());
    }
    let metrics = metrics(problem, model, &d_complex);
    let Some(metrics) = metrics else {
        return Ok(false);
    };
    let delays: Vec<f64> = model
        .delays_s
        .iter()
        .map(|tau| tau * model.omega_scale)
        .collect();
    let mut best = f64::INFINITY;
    let mut stalls = 0;
    loop {
        poll(abort)?;
        let violations = find(problem, model, abort)?;
        let Some(worst) = violations.iter().map(|v| v.top.value).reduce(f64::max) else {
            return Ok(true);
        };
        if worst < best - 0.01 * (best - 1.0) {
            stalls = 0;
        } else {
            stalls += 1;
            if stalls >= 5 {
                return Ok(false);
            }
        }
        best = best.min(worst);
        // Each constraint's gradient over every entry's coefficients.
        let mut gradients: Vec<Vec<Vec<f64>>> = Vec::with_capacity(violations.len());
        let mut targets = Vec::with_capacity(violations.len());
        let mut basis = Vec::new();
        for violation in &violations {
            let s = Complex64::new(0.0, violation.omega);
            basis::evaluate(&model.poles, s, &mut basis);
            let mut gradient = Vec::with_capacity(ports * ports);
            for k in 0..ports {
                for j in 0..ports {
                    let factor = violation.top.left[k].conj()
                        * violation.top.right[j]
                        * (-s * delays[k * ports + j]).exp();
                    gradient.push(
                        basis
                            .iter()
                            .map(|phi| (factor * phi).re)
                            .collect::<Vec<f64>>(),
                    );
                }
            }
            gradients.push(gradient);
            targets.push(vec![(1.0 - MARGIN) - violation.top.value]);
        }
        // δ_e = P_e·Σ λ_l·a_le, with Σ_e a_me·P_e·a_le·λ_l = t_m.
        let scaled: Vec<Vec<Vec<f64>>> = gradients
            .iter()
            .map(|gradient| {
                gradient
                    .iter()
                    .zip(&metrics)
                    .map(|(a, metric)| {
                        (0..order)
                            .map(|i| (0..order).map(|j| metric[i][j] * a[j]).sum())
                            .collect()
                    })
                    .collect()
            })
            .collect();
        let system: Vec<Vec<f64>> = gradients
            .iter()
            .map(|am| {
                scaled
                    .iter()
                    .map(|gl| {
                        am.iter()
                            .zip(gl)
                            .map(|(a, g)| a.iter().zip(g).map(|(x, y)| x * y).sum::<f64>())
                            .sum()
                    })
                    .collect()
            })
            .collect();
        let Some(lambda) = solve_square(system, targets) else {
            return Ok(false);
        };
        for (entry, row) in model.coefficients.iter_mut().enumerate() {
            for (n, value) in row.iter_mut().enumerate() {
                *value += lambda
                    .iter()
                    .zip(&scaled)
                    .map(|(l, g)| l[0] * g[entry][n])
                    .sum::<f64>();
            }
        }
    }
}

/// Each entry's inverse metric for a residue change `δ`: the change's energy
/// over the data's samples, each weighted by its tolerance,
/// `G_e = Σ w²·Re(φφᴴ)`, restricted, when the DC value is given, to the
/// changes that keep it, `φ(0)ᵀ·δ = 0`. A constant term `enforce` scaled is
/// paid back from the residues first, so the DC value stays exact.
fn metrics(
    problem: &Problem,
    model: &mut RationalModel,
    original_constant: &[Complex64],
) -> Option<Vec<Vec<Vec<f64>>>> {
    let order = model.order();
    let basis_rows = problem.basis_rows(&model.poles);
    let mut at_dc = Vec::new();
    basis::evaluate(&model.poles, Complex64::new(0.0, 0.0), &mut at_dc);
    let h: Vec<f64> = at_dc.iter().map(|value| value.re).collect();
    let eye: Vec<Vec<f64>> = (0..order)
        .map(|i| (0..order).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
        .collect();
    let mut metrics = Vec::with_capacity(problem.weights.len());
    for (entry, weights) in problem.weights.iter().enumerate() {
        let mut gram = vec![vec![0.0; order]; order];
        for (row, &w) in basis_rows.iter().zip(weights) {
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
        let mut inverse = solve_square(gram, eye.clone())?;
        if problem.dc.is_some() {
            // P = G⁻¹ − G⁻¹h·hᵀG⁻¹ / (hᵀG⁻¹h), and the constant's change
            // paid back by the least change along G⁻¹h.
            let gh: Vec<f64> = (0..order)
                .map(|i| (0..order).map(|j| inverse[i][j] * h[j]).sum())
                .collect();
            let hgh: f64 = h.iter().zip(&gh).map(|(a, b)| a * b).sum();
            if !(hgh.is_finite() && hgh > 0.0) {
                return None;
            }
            let owed = original_constant[entry].re - model.constant[entry];
            for (value, g) in model.coefficients[entry].iter_mut().zip(&gh) {
                *value += owed * g / hgh;
            }
            for (i, row) in inverse.iter_mut().enumerate() {
                for (j, value) in row.iter_mut().enumerate() {
                    *value -= gh[i] * gh[j] / hgh;
                }
            }
        }
        metrics.push(inverse);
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
