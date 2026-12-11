//! The periodic response of an event orbit to a small-signal input, on the
//! period map's own variational recurrence ([`super::variational`]).
//!
//! - **The forced recurrence.** An input `u(t)` driving the excitation `b`
//!   adds `b·u(t_{k+1})` to each step's right-hand side at the step's end,
//!   where the step's companion equation is solved; the charges' derivative
//!   does not see it, as it sees no independent source. A complex input
//!   runs as two real columns. A switch whose control the input reaches
//!   moves with it: its instant moves by `δτ = −∇c·δx_τ/(∇c·w)`, and the
//!   recurrence carries that move into the charges and the steps around it,
//!   as it does for the period map's Jacobian.
//! - **The periodic response.** For `u(t) = e^{jωt}` the response satisfies
//!   `x(t₀ + T) = e^{jωT}·x(t₀)`: a sweep from rest gives `r(ω)`, the
//!   monodromy `Φ` gives `x(t₀) = (e^{jωT}I − Φ)⁻¹·r(ω)`, and a second sweep
//!   gives `x(t_k)`. The period restarts at `t₀` as every traversal does, so
//!   `Φ` is the period map's own Jacobian: the retained one where the
//!   orbit's mesh is the PSS's, else this mesh's own.
//! - **The read.** Sideband `m` is `Y_m = (1/T)∫x(t)·e^{−jΩ_m t}dt`,
//!   `Ω_m = ω + mω₀`, over absolute time: the trapezoidal rule on the mesh,
//!   except over the step that leaves a switch's landing, which carries the
//!   value its end holds, so the waveform's jump stays at the instant. A
//!   signal that jumps at a switch change `e` (the switch node, a branch
//!   current, an output across a capacitor's series resistance) moves with
//!   the instant: the read takes the derivative of that sum with respect to
//!   the landing's time and the restart's end, which follows it by `s·δτ`,
//!   and that tends to `−(1/T)·J_e·e^{−jΩ_m τ_e}·δτ_e`,
//!   `J_e = x(τ_e+) − x(τ_e−)`, for every `s`.
//!
//! **Calling it.** [`ForcedPeriod::read`] takes any excitation vector, so one
//! period serves several inputs: a periodic loop gain's two forced solves at
//! a probe are two calls. The transposed run is
//! [`super::variational::Recurrence::retreat`] step by step from
//! [`super::variational::Recurrence::end_adjoints`], closed by
//! `Monodromy::solve(.., transposed = true)`; its `forcing` gradient at each
//! step is the response to a source injected there.

use super::monodromy::Monodromy;
use super::newton::Orbit;
use super::pac::{Reading, singular_refusal};
use super::variational::{Recurrence, Variations, Work};
use crate::abort_signal::AbortSignal;
use crate::engine::SimulationError;
use crate::engine::transient::state_capture::CapturedTransientState;
use crate::{Complex64, Value};

/// How closely a probe through this mesh's recurrence must meet the
/// retained monodromy for the retained one to be this mesh's: the arithmetic
/// is the same, so only roundoff separates them. On the buck, boost and
/// discontinuous boost converters the probe misses the certified mesh's map
/// by 1e-14 to 7e-14, and the nearest other mesh's by 5e-10.
pub(super) const SAME_MAP: Value = 1.0e-12;

/// Inputs swept together: their columns share each step's factored solve.
const INPUTS_PER_BLOCK: usize = 16;

/// The linearized period of an event orbit with its switches' timing.
pub(super) struct ForcedPeriod {
    recurrence: Recurrence,
    period: Value,
    /// Every accepted point's absolute time from the start of the period
    /// that holds the boundary.
    phases: Vec<Value>,
    /// Every accepted point's solution.
    solutions: Vec<Vec<Value>>,
    monodromy: Monodromy,
}

impl Orbit<'_> {
    /// The forced period from `image`, whose coordinates are `z`, over
    /// `mesh`, with `retained` the monodromy the PSS certified; `None` where
    /// the recurrence is not the period map's derivative.
    pub(super) fn forced_period(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
        retained: &[Vec<Value>],
    ) -> Result<Option<ForcedPeriod>, SimulationError> {
        let Some(linearized) = self.linearize(image, z, mesh)? else {
            return Ok(None);
        };
        let period = self.config.period();
        let t0 = image.time;
        let end = linearized.times.last().copied().unwrap_or(t0);
        if (end - t0 - period).abs() > 1.0e-9 * period {
            return Err(SimulationError::Circuit(format!(
                "the linearized period ends at {end:.9e} s, not one period after its \
                 boundary at {t0:.9e} s"
            )));
        }
        let origin = (t0 / period).floor() * period;
        let phases = linearized.times.iter().map(|time| time - origin).collect();
        let recurrence = linearized.recurrence;
        let miss = self.retained_miss(&recurrence, z, retained)?;
        log::debug!("event PAC: the retained monodromy misses this mesh's by {miss:?}");
        let phi = if miss.is_some_and(|miss| miss <= SAME_MAP) {
            retained.to_vec()
        } else {
            recurrence.monodromy()?
        };
        let n = recurrence.dimension();
        let flat = phi.into_iter().flatten().collect();
        Ok(Some(ForcedPeriod {
            recurrence,
            period,
            phases,
            solutions: linearized.solutions,
            monodromy: Monodromy::reduce(flat, n),
        }))
    }

    /// How far `retained` is from `recurrence`'s own monodromy, relative to
    /// the larger image: one seeded direction through the recurrence against
    /// the retained map's image of it. `None` when the retained map is not
    /// this recurrence's size.
    pub(super) fn retained_miss(
        &self,
        recurrence: &Recurrence,
        z: &[Value],
        retained: &[Vec<Value>],
    ) -> Result<Option<Value>, SimulationError> {
        let n = recurrence.dimension();
        if retained.len() != n || retained.iter().any(|row| row.len() != n) {
            return Ok(None);
        }
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let direction: Vec<Value> = (0..n)
            .map(|index| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let draw = (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0;
                draw * self.basis.unit(index).scale(z[index])
            })
            .collect();
        let mut variations = recurrence.start(direction.clone(), 1);
        let mut work = Work::default();
        for index in 0..recurrence.len() {
            recurrence.advance(index, &mut variations, None, &mut work)?;
        }
        let predicted: Vec<Value> = retained
            .iter()
            .map(|row| row.iter().zip(&direction).map(|(a, b)| a * b).sum())
            .collect();
        let scale = predicted
            .iter()
            .chain(&variations.x)
            .fold(Value::MIN_POSITIVE, |m, value| m.max(value.abs()));
        let miss = predicted
            .iter()
            .zip(&variations.x)
            .fold(0.0, |m: Value, (a, b)| m.max((a - b).abs()));
        Ok(Some(miss / scale))
    }
}

impl ForcedPeriod {
    /// One sweep of the recurrence for a block of inputs `u(t) = e^{jωt}`
    /// driving `excitation`, one per `omegas`, from `starts` (`n` values per
    /// input), offering every step's index, the block's `δx` before and
    /// after it (input `i`'s real part in column `2i`, its imaginary part in
    /// `2i + 1`) and the step's switch delays to `visit`; returns the block
    /// at the period's end.
    fn sweep(
        &self,
        excitation: &[Value],
        omegas: &[Value],
        starts: &[Complex64],
        mut visit: impl FnMut(usize, &[Value], &Variations),
    ) -> Result<Vec<Complex64>, SimulationError> {
        let n = self.recurrence.dimension();
        let count = 2 * omegas.len();
        let mut x = vec![0.0; n * count];
        for (input, start) in starts.chunks_exact(n).enumerate() {
            for (row, value) in start.iter().enumerate() {
                x[2 * input * n + row] = value.re;
                x[(2 * input + 1) * n + row] = value.im;
            }
        }
        let rows: Vec<(usize, Value)> = excitation
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, value)| *value != 0.0)
            .collect();
        let mut variations = self.recurrence.start(x, count);
        let mut forcing = vec![0.0; n * count];
        let mut before = Vec::with_capacity(n * count);
        let mut work = Work::default();
        for index in 0..self.recurrence.len() {
            let end = self.phases[index + 1];
            for (input, &omega) in omegas.iter().enumerate() {
                let (sin, cos) = (omega * end).sin_cos();
                for &(row, value) in &rows {
                    forcing[2 * input * n + row] = value * cos;
                    forcing[(2 * input + 1) * n + row] = value * sin;
                }
            }
            before.clone_from(&variations.x);
            self.recurrence
                .advance(index, &mut variations, Some(&forcing), &mut work)?;
            visit(index, &before, &variations);
        }
        Ok(complex_columns(&variations.x, n, omegas.len()))
    }

    /// Each input's periodic start `x(t₀) = (e^{jωT}I − Φ)⁻¹·r(ω)`, from a
    /// sweep of the block from rest.
    fn periodic_starts(
        &self,
        excitation: &[Value],
        omegas: &[Value],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let n = self.recurrence.dimension();
        let rest = vec![Complex64::new(0.0, 0.0); n * omegas.len()];
        let ends = self.sweep(excitation, omegas, &rest, |_, _, _| {})?;
        let mut starts = Vec::with_capacity(ends.len());
        for (&omega, r) in omegas.iter().zip(ends.chunks_exact(n)) {
            let rotation = Complex64::from_polar(1.0, omega * self.period);
            let x0 = self
                .monodromy
                .solve(rotation, r.to_vec(), false)
                .ok_or_else(|| singular_refusal(omega))?;
            starts.extend(x0);
        }
        Ok(starts)
    }

    /// The sidebands every reading asks for of the response to `excitation`,
    /// its inputs swept a block at a time and accumulated as the sweep
    /// passes.
    pub(super) fn read(
        &self,
        excitation: &[Value],
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Vec<Complex64>>>, SimulationError> {
        let n = self.recurrence.dimension();
        let last = self.phases.len() - 1;
        let mut spectra = Vec::with_capacity(readings.len());
        for block in readings.chunks(INPUTS_PER_BLOCK) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let omegas: Vec<Value> = block.iter().map(|reading| reading.omega).collect();
            let count = 2 * omegas.len();
            let start = self.periodic_starts(excitation, &omegas)?;
            let mut sums: Vec<Vec<Vec<Complex64>>> = block
                .iter()
                .map(|reading| {
                    let width = reading.entries.map_or(n, |_| 2);
                    vec![vec![Complex64::new(0.0, 0.0); width]; reading.count]
                })
                .collect();
            let entries_of = |reading: &Reading| -> Vec<usize> {
                match reading.entries {
                    None => (0..n).collect(),
                    Some((out, reference)) => std::iter::once(out).chain(reference).collect(),
                }
            };
            let entries: Vec<Vec<usize>> = block.iter().map(entries_of).collect();
            self.sweep(excitation, &omegas, &start, |index, before, after| {
                let (t0, t1) = (self.phases[index], self.phases[index + 1]);
                let changes = self.recurrence.changes(index);
                let (start_share, end_share) = self.rule(index);
                let (w0, w1) = (start_share * (t1 - t0), end_share * (t1 - t0));
                for (input, ((reading, sums), entries)) in
                    block.iter().zip(&mut sums).zip(&entries).enumerate()
                {
                    let column = |x: &[Value], row: usize| {
                        Complex64::new(x[2 * input * n + row], x[(2 * input + 1) * n + row])
                    };
                    for (m, sum) in (reading.first..).zip(sums.iter_mut()) {
                        let frequency = reading.omega + Value::from(m) * fundamental;
                        let weight = |phase: Value| Complex64::from_polar(1.0, -frequency * phase);
                        let (a, b) = (weight(t0) * w0, weight(t1) * w1);
                        for (entry, &row) in sum.iter_mut().zip(entries) {
                            *entry += column(before, row) * a + column(after.x.as_slice(), row) * b;
                        }
                        for change in 0..changes {
                            let delay = Complex64::new(
                                after.delays[change * count + 2 * input],
                                after.delays[change * count + 2 * input + 1],
                            );
                            if delay == Complex64::new(0.0, 0.0) {
                                continue;
                            }
                            let moved = self.edge(index, change, frequency, entries, last);
                            for (entry, value) in sum.iter_mut().zip(moved) {
                                *entry += value * delay;
                            }
                        }
                    }
                }
            })?;
            for (reading, mut sums) in block.iter().zip(sums) {
                for sum in &mut sums {
                    sum.iter_mut().for_each(|entry| *entry /= self.period);
                    if let Some((_, reference)) = reading.entries {
                        let referred = reference.map_or(Complex64::new(0.0, 0.0), |_| sum[1]);
                        *sum = vec![sum[0] - referred];
                    }
                }
                spectra.push(sums);
            }
        }
        Ok(spectra)
    }

    /// The quadrature rule of step `index`: the shares of its start's and
    /// its end's values. The step that leaves a switch's landing carries the
    /// value its end holds, so the waveform's jump stays at the instant.
    fn rule(&self, index: usize) -> (Value, Value) {
        if self.recurrence.changes(index) == 0 {
            (0.5, 0.5)
        } else {
            (0.0, 1.0)
        }
    }

    /// The read's derivative with respect to the instant of switch change
    /// `change` at step `index`'s start, at frequency `frequency`, on
    /// `entries`. The landing `L` is the step's start, and the restart's end
    /// `L + 1` follows the instant by `s`. With `g_j = x_j·e^{−jΩt_j}` and
    /// `a_j` point `j`'s weight in the sum `S`, it is `∂S/∂t_L + s·∂S/∂t_{L+1}`,
    /// each with its samples held and its weight's own rotation `−jΩ·a_j·g_j`,
    /// and `a_L·w·e^{−jΩt_L}`, the landing's sample moving with its instant.
    fn edge(
        &self,
        index: usize,
        change: usize,
        frequency: Value,
        entries: &[usize],
        last: usize,
    ) -> Vec<Complex64> {
        let (slope, follows) = self.recurrence.change(index, change);
        let t = |point: usize| self.phases[point];
        let rotation = |point: usize| Complex64::from_polar(1.0, -frequency * t(point));
        let spin = Complex64::new(0.0, -frequency);
        // `∂S/∂t_j` with the samples held, and `a_j`.
        let time_rate = |point: usize, row: usize| -> (Complex64, Value) {
            let g = |point: usize| self.solutions[point][row] * rotation(point);
            let mut rate = Complex64::new(0.0, 0.0);
            let mut weight = 0.0;
            if let Some(previous) = point.checked_sub(1) {
                let (start, end) = self.rule(previous);
                rate += g(previous) * start + g(point) * end;
                weight += end * (t(point) - t(previous));
            }
            if point < last {
                let (start, end) = self.rule(point);
                rate -= g(point) * start + g(point + 1) * end;
                weight += start * (t(point + 1) - t(point));
            }
            (rate + spin * weight * g(point), weight)
        };
        entries
            .iter()
            .map(|&row| {
                let (landing, weight) = time_rate(index, row);
                let (restart, _) = time_rate(index + 1, row);
                landing + weight * rotation(index) * slope[row] + follows * restart
            })
            .collect()
    }
}

/// The complex values of `inputs` blocks of `n` held as real and imaginary
/// columns.
fn complex_columns(x: &[Value], n: usize, inputs: usize) -> Vec<Complex64> {
    let mut values = Vec::with_capacity(n * inputs);
    for input in 0..inputs {
        let (re, im) = x[2 * input * n..2 * (input + 1) * n].split_at(n);
        values.extend(re.iter().zip(im).map(|(re, im)| Complex64::new(*re, *im)));
    }
    values
}
