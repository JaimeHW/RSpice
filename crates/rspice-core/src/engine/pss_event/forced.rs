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
//!   `Ω_m = ω + mω₀`, over absolute time, of the waveform the steps carry:
//!   the line between a step's ends, and over an order-one step the value
//!   its end holds, which is what the step's balance integrates. The step
//!   that leaves a landing is one, so the waveform's jump stays at the
//!   instant, and the laws the steps solve, an inductor's volt-seconds and a
//!   capacitor's charge, hold between the sidebands too. A signal that
//!   jumps at a change `e` (the switch node, a branch current, an output
//!   across a capacitor's series resistance) moves with the instant: the read
//!   takes the derivative of that integral with respect to the landing's time
//!   and the ends of the steps that follow it, and that tends to
//!   `−(1/T)·J_e·e^{−jΩ_m τ_e}·δτ_e`, `J_e = x(τ_e+) − x(τ_e−)`.
//!
//! **Calling it.** [`ForcedPeriod::read`] takes any excitation vector, so one
//! period serves several inputs: a periodic loop gain's two forced solves at
//! a probe are two calls.
//!
//! **The transpose.** [`ForcedPeriod::transpose`] runs the same arithmetic
//! backwards for a block of linear functionals of the periodic response,
//! each given by its weights on every point's `δx` and every change's
//! `δτ` ([`Functional`]; [`ForcedPeriod::sideband`] is the read's own): from
//! the period's end, [`super::variational::Recurrence::retreat`] step by
//! step with each point's and each change's weight injected where the
//! forward read takes it, to the start's gradient `μ`; the periodicity's
//! transpose `(e^{jωT}I − Φᵀ)·ν = μ`; and a second backward run from `ν`.
//! The gradient that run offers at each step is the functional's response
//! to a source injected at the step's end, so for any excitation `b` the
//! read is `Σ_k g_kᵀ·b·e^{jωt_k}`; beside it is the gradient with respect to
//! the charges' rate there, which a current the rate does not carry on (one
//! injected into that step's balance alone) subtracts.

use super::instances::Declined;
use super::monodromy::Monodromy;
use super::newton::Orbit;
use super::pac::{Reading, Spectra, instance_refusal, singular_refusal};
use super::pnoise::{NoiseCatalog, PointNoise};
use super::variational::{Recurrence, Variations, Work};
use crate::abort_signal::AbortSignal;
use crate::engine::transient::state_capture::CapturedTransientState;
use crate::engine::{PssAnalysisResult, SimulationError};
use crate::identity::AnalysisKind;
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
    /// The analysis that reads it, which its refusals name.
    analysis: AnalysisKind,
    recurrence: Recurrence,
    period: Value,
    /// Every accepted point's absolute time from the start of the period
    /// that holds the boundary.
    phases: Vec<Value>,
    /// The mesh the period was traversed over.
    mesh: Vec<Value>,
    /// Every accepted point's solution.
    solutions: Vec<Vec<Value>>,
    monodromy: Monodromy,
    /// Every accepted point's device noise sources, when collected.
    noise: Vec<Vec<PointNoise>>,
}

/// What [`ForcedPeriod::transpose`] offers at each step: the step's index,
/// the gradient with respect to a source injected at its end, and the
/// gradient with respect to the charges' rate there.
type StepVisit<'a> = dyn FnMut(usize, &[Complex64], &[Complex64]) + 'a;

/// A linear functional of the periodic response: its weights on `δx` at
/// every accepted point, as `(unknown, weight)` pairs, and on the `δτ` of
/// the change each step starts with, zero for a step that starts with none.
#[derive(Clone, Debug, Default)]
pub(super) struct Functional {
    pub(super) points: Vec<Vec<(usize, Complex64)>>,
    pub(super) delays: Vec<Complex64>,
}

impl Functional {
    /// A functional with no weight, shaped for `period`.
    pub(super) fn empty(period: &ForcedPeriod) -> Self {
        Self {
            points: vec![Vec::new(); period.phases.len()],
            delays: vec![Complex64::new(0.0, 0.0); period.recurrence.len()],
        }
    }

    /// Weight `weight` on `δx_point` at `output`, less its reference's.
    pub(super) fn add_point(
        &mut self,
        point: usize,
        (output, reference): (usize, Option<usize>),
        weight: Complex64,
    ) {
        self.points[point].push((output, weight));
        if let Some(reference) = reference {
            self.points[point].push((reference, -weight));
        }
    }
}

/// Why a period's small signal runs on steps that hold every switch to its
/// instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldBecause {
    /// No recurrence states the period: the dialect, or a device that keeps
    /// a state of its own.
    Unstated,
    /// The period map did not confirm the recurrence that states it.
    Unconfirmed,
}

impl Orbit<'_> {
    /// Why the period from `image`, whose coordinates are `z`, over `mesh`
    /// is held where the recurrence does not answer `analysis` for it, which
    /// is refused where a Verilog-A instance is why.
    pub(super) fn held(
        &self,
        analysis: AnalysisKind,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
    ) -> Result<HeldBecause, SimulationError> {
        match self.linearize(image, z, mesh)? {
            Ok(_) => Ok(HeldBecause::Unconfirmed),
            Err(Declined(None)) => Ok(HeldBecause::Unstated),
            Err(Declined(Some(obstacle))) => Err(instance_refusal(analysis, &obstacle)),
        }
    }

    /// The forced period from `image`, whose coordinates are `z`, over
    /// `mesh`, with `retained` the orbit the PSS certified; `None` where the
    /// recurrence is not the period map's derivative, by its own scope or
    /// because the PSS measured the map and found it was not. What a Verilog-A
    /// instance does that it cannot carry is refused to `analysis`.
    pub(super) fn forced_period(
        &self,
        analysis: AnalysisKind,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
        retained: Option<&PssAnalysisResult>,
    ) -> Result<Option<ForcedPeriod>, SimulationError> {
        self.forced_period_with_noise(analysis, image, z, mesh, retained, None)
    }

    /// [`Orbit::forced_period`], with every device noise source read at
    /// every accepted point when `noise` asks for them.
    pub(super) fn forced_period_with_noise(
        &self,
        analysis: AnalysisKind,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
        retained: Option<&PssAnalysisResult>,
        noise: Option<&NoiseCatalog>,
    ) -> Result<Option<ForcedPeriod>, SimulationError> {
        if retained.is_some_and(|orbit| !orbit.recurrence_confirmed) {
            return Ok(None);
        }
        let retained = retained.map_or(&[][..], |orbit| &orbit.monodromy);
        let linearized = match self.linearize_with_noise(image, z, mesh, noise)? {
            Ok(linearized) => linearized,
            Err(Declined(None)) => return Ok(None),
            Err(Declined(Some(obstacle))) => return Err(instance_refusal(analysis, &obstacle)),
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
        let mut phi = if miss.is_some_and(|miss| miss <= SAME_MAP) {
            retained.to_vec()
        } else {
            recurrence.monodromy()?
        };
        // What nothing moves is no undamped response of the circuit, as its
        // multiplier of one would say.
        for &constant in recurrence.constants() {
            phi[constant].fill(0.0);
        }
        let n = recurrence.state_dimension();
        let flat = phi.into_iter().flatten().collect();
        let monodromy = if self.basis.instance_slots() == 0 {
            Monodromy::reduce(flat, n)
        } else {
            Monodromy::balanced(flat, n)
        };
        Ok(Some(ForcedPeriod {
            analysis,
            recurrence,
            period,
            phases,
            mesh: mesh.to_vec(),
            solutions: linearized.solutions,
            monodromy,
            noise: linearized.noise,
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
        let n = recurrence.state_dimension();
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
                draw * self.basis.scale(index, z[index])
            })
            .collect();
        let mut variations = recurrence.start_state(&direction, 1);
        let mut work = Work::default();
        for index in 0..recurrence.len() {
            recurrence.advance(index, &mut variations, None, &mut work)?;
        }
        let end = recurrence.state(&variations);
        let predicted: Vec<Value> = retained
            .iter()
            .map(|row| row.iter().zip(&direction).map(|(a, b)| a * b).sum())
            .collect();
        let scale = predicted
            .iter()
            .chain(&end)
            .fold(Value::MIN_POSITIVE, |m, value| m.max(value.abs()));
        let miss = predicted
            .iter()
            .zip(&end)
            .fold(0.0, |m: Value, (a, b)| m.max((a - b).abs()));
        Ok(Some(miss / scale))
    }
}

/// What noise reaches through rows that hold no charge
/// ([`ForcedPeriod::unbounded_jitter`]).
pub(super) enum Reached<'a> {
    /// The instant of a change, by its crossing's gradient: the nodes whose
    /// difference changes state.
    Change(&'a [(usize, Value)]),
    /// The samples of a `zi_*` filter, by what a sentence calls it.
    Samples(&'a str),
}

/// A change's instant, or a filter's samples, that noise reaches through rows
/// that hold no charge ([`ForcedPeriod::unbounded_jitter`]).
pub(super) struct UnboundedJitter<'a> {
    pub(super) reached: Reached<'a>,
    /// Each noise source that reaches it, by its place at the instant's
    /// point.
    pub(super) sources: Vec<usize>,
    /// The rows, holding no charge, at which those sources reach it.
    pub(super) rows: Vec<usize>,
}

impl ForcedPeriod {
    /// One sweep of the recurrence for a block of inputs `u(t) = e^{jωt}`
    /// driving `excitation`, one per `omegas`, from `starts` (a state of
    /// [`Recurrence::state_dimension`] values per input), offering every
    /// step's index, the block's `δx` before and after it (input `i`'s real
    /// part in column `2i`, its imaginary part in `2i + 1`) and the step's
    /// switch delays to `visit`; returns the block's states at the period's
    /// end.
    fn sweep(
        &self,
        excitation: &[Value],
        omegas: &[Value],
        starts: &[Complex64],
        mut visit: impl FnMut(usize, &[Value], &Variations),
    ) -> Result<Vec<Complex64>, SimulationError> {
        let (n, d) = (
            self.recurrence.dimension(),
            self.recurrence.state_dimension(),
        );
        let count = 2 * omegas.len();
        let mut state = vec![0.0; d * count];
        for (input, start) in starts.chunks_exact(d).enumerate() {
            for (row, value) in start.iter().enumerate() {
                state[2 * input * d + row] = value.re;
                state[(2 * input + 1) * d + row] = value.im;
            }
        }
        let rows: Vec<(usize, Value)> = excitation
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, value)| *value != 0.0)
            .collect();
        let mut variations = self.recurrence.start_state(&state, count);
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
        let end = self.recurrence.state(&variations);
        Ok(complex_columns(&end, d, omegas.len()))
    }

    /// Each input's periodic start `x(t₀) = (e^{jωT}I − Φ)⁻¹·r(ω)`, from a
    /// sweep of the block from rest.
    fn periodic_starts(
        &self,
        excitation: &[Value],
        omegas: &[Value],
    ) -> Result<Vec<Complex64>, SimulationError> {
        let d = self.recurrence.state_dimension();
        let rest = vec![Complex64::new(0.0, 0.0); d * omegas.len()];
        let ends = self.sweep(excitation, omegas, &rest, |_, _, _| {})?;
        let mut starts = Vec::with_capacity(ends.len());
        for (&omega, r) in omegas.iter().zip(ends.chunks_exact(d)) {
            let rotation = Complex64::from_polar(1.0, omega * self.period);
            let x0 = self
                .monodromy
                .solve(rotation, r.to_vec(), false)
                .ok_or_else(|| singular_refusal(self.analysis, omega))?;
            starts.extend(x0);
        }
        Ok(starts)
    }

    /// The sidebands every reading asks for of the response to `excitation`,
    /// its inputs swept a block at a time and accumulated as the sweep
    /// passes. A reading of every unknown is of the circuit's own.
    pub(super) fn read(
        &self,
        excitation: &[Value],
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Vec<Complex64>>>, SimulationError> {
        Ok(self
            .read_sized(excitation, readings, fundamental, abort)?
            .sidebands)
    }

    /// [`ForcedPeriod::read`], with the size of each waveform a reading's
    /// sidebands are read from ([`Spectra::sizes`]): the same sum over the
    /// steps with each weight's magnitude, `h/2` at either end of a step
    /// that carries a line and `h` at the end of one that carries its end's
    /// value, which no weight at any frequency exceeds, and each moving
    /// edge's term at its largest over the sidebands.
    pub(super) fn read_sized(
        &self,
        excitation: &[Value],
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Spectra, SimulationError> {
        let n = self.recurrence.dimension();
        let circuit = self.recurrence.circuit_dimension();
        let last = self.phases.len() - 1;
        let mut spectra = Vec::with_capacity(readings.len());
        let mut all_sizes = Vec::with_capacity(readings.len());
        for block in readings.chunks(INPUTS_PER_BLOCK) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let omegas: Vec<Value> = block.iter().map(|reading| reading.omega).collect();
            let start = self.periodic_starts(excitation, &omegas)?;
            let mut sums: Vec<Vec<Vec<Complex64>>> = block
                .iter()
                .map(|reading| {
                    let width = reading.entries.map_or(circuit, |_| 2);
                    vec![vec![Complex64::new(0.0, 0.0); width]; reading.count]
                })
                .collect();
            let entries_of = |reading: &Reading| -> Vec<usize> {
                match reading.entries {
                    None => (0..circuit).collect(),
                    Some((out, reference)) => std::iter::once(out).chain(reference).collect(),
                }
            };
            let entries: Vec<Vec<usize>> = block.iter().map(entries_of).collect();
            let mut sizes: Vec<Vec<Value>> = block
                .iter()
                .map(|reading| vec![0.0; reading.entries.map_or(circuit, |_| 1)])
                .collect();
            self.sweep(excitation, &omegas, &start, |index, before, after| {
                let h = self.phases[index + 1] - self.phases[index];
                let (h0, h1) = if self.recurrence.first_order(index) {
                    (0.0, h)
                } else {
                    (0.5 * h, 0.5 * h)
                };
                for (input, (((reading, sums), entries), size)) in block
                    .iter()
                    .zip(&mut sums)
                    .zip(&entries)
                    .zip(&mut sizes)
                    .enumerate()
                {
                    let column = |x: &[Value], row: usize| {
                        Complex64::new(x[2 * input * n + row], x[(2 * input + 1) * n + row])
                    };
                    // The waveform's value at either end, referred where the
                    // reading takes a difference.
                    let value = |x: &[Value], at: usize| match reading.entries {
                        None => column(x, at),
                        Some((out, reference)) => {
                            column(x, out)
                                - reference.map_or(Complex64::new(0.0, 0.0), |row| column(x, row))
                        }
                    };
                    for (at, size) in size.iter_mut().enumerate() {
                        *size += h0 * value(before, at).norm() + h1 * value(&after.x, at).norm();
                    }
                    let mut impulses: Option<Vec<Value>> = None;
                    for (m, sum) in (reading.first..).zip(sums.iter_mut()) {
                        let frequency = reading.omega + Value::from(m) * fundamental;
                        let (a, b) = self.weights(index, frequency);
                        for (entry, &row) in sum.iter_mut().zip(entries) {
                            *entry += column(before, row) * a + column(after.x.as_slice(), row) * b;
                        }
                        let Some(&[re, im]) = after.delays().chunks_exact(2).nth(input) else {
                            continue;
                        };
                        let delay = Complex64::new(re, im);
                        if delay == Complex64::new(0.0, 0.0) {
                            continue;
                        }
                        let moved = self.edge(index, frequency, entries, last);
                        let referred = match reading.entries {
                            None => moved.clone(),
                            Some(_) => {
                                vec![moved[0] - moved.get(1).copied().unwrap_or_default()]
                            }
                        };
                        let largest = impulses.get_or_insert_with(|| vec![0.0; size.len()]);
                        for (largest, value) in largest.iter_mut().zip(referred) {
                            *largest = largest.max((value * delay).norm());
                        }
                        for (entry, value) in sum.iter_mut().zip(moved) {
                            *entry += value * delay;
                        }
                    }
                    for (size, impulse) in size.iter_mut().zip(impulses.into_iter().flatten()) {
                        *size += impulse;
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
            for mut sizes in sizes {
                sizes.iter_mut().for_each(|size| *size /= self.period);
                all_sizes.push(sizes);
            }
        }
        Ok(Spectra {
            sidebands: spectra,
            sizes: all_sizes,
        })
    }

    /// Where a steady unit of `excitation` leaves every coordinate of the
    /// state at the period's end, its start held.
    pub(super) fn driven_end(&self, excitation: &[Value]) -> Result<Vec<Value>, SimulationError> {
        let rest = vec![Complex64::new(0.0, 0.0); self.recurrence.state_dimension()];
        let end = self.sweep(excitation, &[0.0], &rest, |_, _, _| {})?;
        Ok(end.iter().map(|value| value.re).collect())
    }

    /// Whether the map of `orbit` from `start`, whose coordinates are `z`,
    /// answers a steady `excitation` as this period does
    /// ([`Orbit::confirms_response`]).
    pub(super) fn confirmed(
        &self,
        orbit: &Orbit<'_>,
        (start, z): (&CapturedTransientState, &[Value]),
        excitation: &[Value],
    ) -> Result<bool, SimulationError> {
        let response = self.driven_end(excitation)?;
        orbit.confirms_response(start, z, &self.mesh, excitation, &response)
    }

    /// How many unknowns a variation has.
    pub(super) fn dimension(&self) -> usize {
        self.recurrence.dimension()
    }

    /// Each change whose instant noise reaches through rows that hold no
    /// charge ([`Recurrence::instantaneous_reach`]), and each `zi_*` filter
    /// whose samples it reaches so. Such noise moves the instant or the sample
    /// by its own value there, a sample of white noise, whose spread
    /// has no bound: a step of length `h` reads it as `1/h` times its
    /// density. A reach within the rounding of the solve that finds it, 64ε
    /// of the largest at a source's largest gain, is none.
    ///
    /// Holding the rows where the noise reaches can open another path that
    /// cancelled while they moved together: a sense resistor's two nodes
    /// riding on the same supply hide the switch above them until the lower
    /// node is held. So the rows found are held and the instant read again
    /// until no noise reaches it, and every source and row met is named:
    /// charge at all of those rows cuts every path.
    pub(super) fn unbounded_jitter(&self) -> Vec<UnboundedJitter<'_>> {
        // The sources that reach what `reach` reads with some rows held, and the
        // rows they reach it through.
        let through = |noise: &[PointNoise], reach: &dyn Fn(&[usize]) -> Option<Vec<Value>>| {
            let mut sources: Vec<usize> = Vec::new();
            let mut rows: Vec<usize> = Vec::new();
            while let Some(reach) = reach(&rows) {
                let largest = reach
                    .iter()
                    .fold(0.0, |most: Value, value| most.max(value.abs()));
                let floor = 64.0 * Value::EPSILON * largest;
                let at = |node: usize| node.checked_sub(1).map_or(0.0, |row| reach[row]);
                let mut more = Vec::new();
                for (place, source) in noise.iter().enumerate() {
                    let reached = source.reach(at).abs();
                    if source.density == 0.0 || reached <= floor * source.largest_gain() {
                        continue;
                    }
                    if !sources.contains(&place) {
                        sources.push(place);
                    }
                    for row in source.entered().map(|row| row - 1) {
                        if reach[row].abs() > floor && !more.contains(&row) {
                            more.push(row);
                        }
                    }
                }
                // A held row reads zero, so each pass that finds noise holds
                // a row more, and the passes end.
                if more.is_empty() {
                    break;
                }
                rows.extend(more);
            }
            sources.sort_unstable();
            rows.sort_unstable();
            (sources, rows)
        };
        let mut found = Vec::new();
        for index in 0..self.recurrence.len() {
            if let Some((gradient, _)) = self.recurrence.instantaneous_reach(index, &[]) {
                let (sources, rows) = through(self.point_noise(index), &|held| {
                    let (_, reach) = self.recurrence.instantaneous_reach(index, held)?;
                    Some(reach)
                });
                found.push(UnboundedJitter {
                    reached: Reached::Change(gradient),
                    sources,
                    rows,
                });
            }
            for &input in self.recurrence.sampled_inputs(index) {
                let Some(name) = self.recurrence.sampler(input) else {
                    continue;
                };
                let (sources, rows) = through(self.point_noise(index + 1), &|held| {
                    self.recurrence.end_reach(index, &[(input, 1.0)], held)
                });
                found.push(UnboundedJitter {
                    reached: Reached::Samples(name),
                    sources,
                    rows,
                });
            }
        }
        found.retain(|jitter| !jitter.sources.is_empty());
        found
    }

    pub(super) fn period(&self) -> Value {
        self.period
    }

    /// Every accepted point's absolute time from the start of the period
    /// that holds the boundary.
    pub(super) fn phases(&self) -> &[Value] {
        &self.phases
    }

    /// Every accepted point's solution.
    pub(super) fn solutions(&self) -> &[Vec<Value>] {
        &self.solutions
    }

    /// The device noise sources at accepted point `point`.
    pub(super) fn point_noise(&self, point: usize) -> &[PointNoise] {
        &self.noise[point]
    }

    /// The charge a unit current added to each step's balance carries into
    /// the period ([`Recurrence::step_charges`]).
    pub(super) fn step_charges(&self) -> Vec<Value> {
        self.recurrence.step_charges()
    }

    /// Which rows of step `index` hold a charge at either of its ends.
    pub(super) fn dynamic_rows(&self, index: usize) -> Vec<bool> {
        self.recurrence.dynamic_rows(index)
    }

    /// How much of step `index`'s balance its start's currents hold.
    pub(super) fn start_share(&self, index: usize) -> Value {
        let h = self.phases[index + 1] - self.phases[index];
        self.recurrence.start_share(index, h)
    }

    /// `i₁`, how much of step `index`'s start rate its balance carries.
    pub(super) fn carried_rate(&self, index: usize) -> Value {
        self.recurrence.carried_rate(index)
    }

    /// Whether step `index` leaves a landing.
    pub(super) fn leaves_landing(&self, index: usize) -> bool {
        self.recurrence.change(index).is_some()
    }

    /// The read's sideband at `frequency` (`Ω_m = ω + mω₀`) of `output` less
    /// its reference, as a functional: the weights [`ForcedPeriod::read`]
    /// sums with, its quadrature on each point and its edge term on each
    /// switch change, over `T`.
    pub(super) fn sideband(&self, frequency: Value, output: (usize, Option<usize>)) -> Functional {
        let last = self.phases.len() - 1;
        let mut functional = Functional::empty(self);
        let entries: Vec<usize> = std::iter::once(output.0).chain(output.1).collect();
        for index in 0..self.recurrence.len() {
            let (start, end) = self.weights(index, frequency);
            functional.add_point(index, output, start / self.period);
            functional.add_point(index + 1, output, end / self.period);
            if self.leaves_landing(index) {
                let moved = self.edge(index, frequency, &entries, last);
                let referred = moved.get(1).copied().unwrap_or(Complex64::new(0.0, 0.0));
                functional.delays[index] = (moved[0] - referred) / self.period;
            }
        }
        functional
    }

    /// The transposed periodic response for a block of functionals, the
    /// `p`th of the response to inputs whose period-to-period factor is
    /// `e^{jω_pT}`, `ω_p = omegas[p]`: offers each step's index to `visit`
    /// with every functional's gradients (`n` values apiece) with respect to
    /// a source injected at the step's end and to the charges' rate there. A
    /// frequency whose rotation is a multiplier of the orbit is refused by
    /// `singular`.
    pub(super) fn transpose(
        &self,
        omegas: &[Value],
        functionals: &[Functional],
        singular: impl Fn(Value) -> SimulationError,
        mut visit: impl FnMut(usize, &[Complex64], &[Complex64]),
    ) -> Result<(), SimulationError> {
        let (n, d) = (
            self.recurrence.dimension(),
            self.recurrence.state_dimension(),
        );
        let steps = self.recurrence.len();
        let count = 2 * functionals.len();
        let inject_points = |point: usize, x: &mut [Value]| {
            for (p, functional) in functionals.iter().enumerate() {
                for &(row, weight) in &functional.points[point] {
                    x[2 * p * n + row] += weight.re;
                    x[(2 * p + 1) * n + row] += weight.im;
                }
            }
        };
        let inject_delays = |index: usize, delays: &mut [Value]| {
            for (p, functional) in functionals.iter().enumerate() {
                delays[2 * p] += functional.delays[index].re;
                delays[2 * p + 1] += functional.delays[index].im;
            }
        };
        let mut work = Work::default();
        let mut forcing = Vec::with_capacity(n * count);
        let inputs = functionals.len();
        let mut sweep = |end: Vec<Value>,
                         visit: &mut StepVisit<'_>|
         -> Result<Vec<Complex64>, SimulationError> {
            let mut adjoints = self.recurrence.end_adjoints(&end, count);
            inject_points(steps, &mut adjoints.x);
            if let Some(index) = steps.checked_sub(1) {
                inject_delays(index, adjoints.delays_mut());
            }
            for index in (0..steps).rev() {
                let rate = complex_columns(adjoints.rate(), n, inputs);
                self.recurrence
                    .retreat(index, &mut adjoints, &mut forcing, &mut work)?;
                visit(index, &complex_columns(&forcing, n, inputs), &rate);
                inject_points(index, &mut adjoints.x);
                if let Some(previous) = index.checked_sub(1) {
                    inject_delays(previous, adjoints.delays_mut());
                }
            }
            let gradient = self.recurrence.start_gradient(&adjoints);
            Ok(complex_columns(&gradient, d, inputs))
        };
        let starts = sweep(vec![0.0; d * count], &mut |_, _, _| {})?;
        let mut end = vec![0.0; d * count];
        for (p, (&omega, start)) in omegas.iter().zip(starts.chunks_exact(d)).enumerate() {
            let rotation = Complex64::from_polar(1.0, omega * self.period);
            let closed = self
                .monodromy
                .solve(rotation, start.to_vec(), true)
                .ok_or_else(|| singular(omega))?;
            for (row, value) in closed.iter().enumerate() {
                end[2 * p * d + row] = value.re;
                end[(2 * p + 1) * d + row] = value.im;
            }
        }
        sweep(end, &mut visit)?;
        Ok(())
    }

    /// The weights of step `index`'s start and end in `∫x(t)·e^{−jΩt}dt`
    /// over it, `Ω = frequency`, for the waveform the step carries: the line
    /// between its ends, or over an order-one step its end's value.
    fn weights(&self, index: usize, frequency: Value) -> (Complex64, Complex64) {
        let (t0, t1) = (self.phases[index], self.phases[index + 1]);
        let start = Complex64::from_polar(t1 - t0, -frequency * t0);
        let (flat, ramp) = transforms(frequency * (t1 - t0));
        if self.recurrence.first_order(index) {
            (Complex64::new(0.0, 0.0), start * flat)
        } else {
            (start * (flat - ramp), start * ramp)
        }
    }

    /// The read's derivative with respect to the instant of the change at
    /// step `index`'s start, at frequency `frequency`, on `entries`. The
    /// landing `L` is the step's start, and the ends `L + i` of the steps
    /// that leave it follow the instant by `s_i`. With `a_j` point `j`'s
    /// weight in the integral `S`, it is `∂S/∂t_L + Σ s_i·∂S/∂t_{L+i}`, each
    /// with its samples held, and `a_L·w`, the landing's sample moving with
    /// its instant. A step's end at `t` adds `x·e^{−jΩt}` of the value it carries
    /// there, its start takes it away, and the line between two samples held
    /// tilts by `−(x₁ − x₀)/h` times the weight of the end that moves. A
    /// signal on a line through the change adds nothing but what its own
    /// samples' variations take back, so one the input does not reach reads
    /// zero on every mesh.
    fn edge(
        &self,
        index: usize,
        frequency: Value,
        entries: &[usize],
        last: usize,
    ) -> Vec<Complex64> {
        let Some((slope, follows)) = self.recurrence.change(index) else {
            return vec![Complex64::new(0.0, 0.0); entries.len()];
        };
        let ends: Vec<(usize, Value)> = (index + 1..)
            .zip(follows)
            .filter(|(_, follows)| *follows != 0.0)
            .collect();
        let t = |point: usize| self.phases[point];
        let rotation = |point: usize| Complex64::from_polar(1.0, -frequency * t(point));
        // `∂S/∂t_j` with the samples held, and `a_j`.
        let time_rate = |point: usize, row: usize| -> (Complex64, Complex64) {
            let x = |point: usize| self.solutions[point][row];
            let tilt = |step: usize| (x(step + 1) - x(step)) / (t(step + 1) - t(step));
            let mut rate = Complex64::new(0.0, 0.0);
            let mut weight = Complex64::new(0.0, 0.0);
            if let Some(previous) = point.checked_sub(1) {
                let (_, end) = self.weights(previous, frequency);
                rate += rotation(point) * x(point);
                if !self.recurrence.first_order(previous) {
                    rate -= end * tilt(previous);
                }
                weight += end;
            }
            if point < last {
                let (start, _) = self.weights(point, frequency);
                if self.recurrence.first_order(point) {
                    rate -= rotation(point) * x(point + 1);
                } else {
                    rate -= rotation(point) * x(point) + start * tilt(point);
                }
                weight += start;
            }
            (rate, weight)
        };
        entries
            .iter()
            .map(|&row| {
                let (landing, weight) = time_rate(index, row);
                let moved = landing + weight * slope[row];
                ends.iter().fold(moved, |moved, &(point, follows)| {
                    moved + time_rate(point, row).0 * follows
                })
            })
            .collect()
    }
}

/// `∫₀¹e^{−jθu}du` and `∫₀¹u·e^{−jθu}du`. Their closed forms lose to
/// cancellation what `θ²` is below 1, where the series converges to roundoff
/// in a few terms.
fn transforms(theta: Value) -> (Complex64, Complex64) {
    let one = Complex64::new(1.0, 0.0);
    if theta.abs() >= 1.0 {
        let end = Complex64::from_polar(1.0, -theta);
        let turn = Complex64::new(0.0, theta);
        return (
            (one - end) / turn,
            (end * (one + turn) - one) / (theta * theta),
        );
    }
    let (mut flat, mut ramp) = (one, one * 0.5);
    let mut term = one;
    for k in 1..=18_u32 {
        let k = Value::from(k);
        term *= Complex64::new(0.0, -theta / k);
        flat += term / (k + 1.0);
        ramp += term / (k + 2.0);
        if term.norm() <= Value::EPSILON {
            break;
        }
    }
    (flat, ramp)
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
