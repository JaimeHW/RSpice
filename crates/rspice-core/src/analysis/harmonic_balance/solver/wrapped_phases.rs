//! Phases that wrap: integrals an orbit repeats after whole turns.
//!
//! An `idtmod` whose integral `θ` advances `k` whole moduli in a period is
//! carried by its input `u` and by `y`, the periodic part of its integral:
//! `θ(t) = k·M·t/T + y(t)`. Its DC row holds the input's mean at `k·M/T`. A
//! solve fixes `k` from the state it starts at, moves each phase only through
//! what the circuit makes of it, and refuses an orbit whose phase does not
//! close or whose equations see the wrap itself.

use super::integrals::prescribed::primitive_value;
use super::newton::{ExactRhs, HbNewtonStep};
use super::*;

/// An `idtmod` site's modulus and offset, fixed by constants and parameters,
/// and `k·M/T`, the mean rate of the `k` whole turns its integral makes in a
/// period.
#[derive(Debug, Clone, Copy)]
pub(super) struct Wrap {
    pub(super) modulus: Value,
    pub(super) offset: Value,
    pub(super) rate: Value,
}

/// An `idtmod` site as the solver closes it: its rows, its wrap, the rate of
/// its turns, and the instance a message names.
#[derive(Debug, Clone)]
pub(super) struct WrappedPhase {
    pub(super) input: usize,
    pub(super) output: usize,
    pub(super) modulus: Value,
    pub(super) rate: Value,
    pub(super) instance: String,
}

impl Wrap {
    /// Turn at the whole number of turns per period nearest what an input of
    /// mean `mean` makes.
    pub(super) fn turn_at(&mut self, mean: Value, period: Value) {
        let turns = (mean * period / self.modulus).round();
        self.rate = turns * self.modulus / period;
    }

    /// The instants of the period where the integral crosses a whole number
    /// of moduli past the offset. `periodic` gives the integral's periodic
    /// part at an instant, and `samples` intervals of the period are searched.
    pub(super) fn crossings(
        &self,
        periodic: impl Fn(Value) -> Value,
        (period, samples): (Value, usize),
    ) -> Vec<Value> {
        let integral = |time: Value| self.rate.mul_add(time, periodic(time));
        let turn = |time: Value| ((integral(time) - self.offset) / self.modulus).floor();
        let mut instants = Vec::new();
        for sample in 0..samples {
            let (start, end) = (
                period * sample as Value / samples as Value,
                period * (sample + 1) as Value / samples as Value,
            );
            let (first, last) = (turn(start), turn(end));
            let (low, high) = (first.min(last), first.max(last));
            let mut level = low + 1.0;
            while level <= high {
                let target = level.mul_add(self.modulus, self.offset);
                let below = |time: Value| (integral(time) < target) == (first < last);
                let (mut lo, mut hi) = (start, end);
                while hi - lo > Value::EPSILON * period {
                    let mid = 0.5 * (lo + hi);
                    if below(mid) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                instants.push(0.5 * (lo + hi));
                level += 1.0;
            }
        }
        instants
    }
}

impl HbSolver {
    /// Fix each `idtmod` phase's whole turns per period from the state the
    /// periodic solve starts from.
    pub(super) fn fix_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        let waves = self.native_state_waveforms(state)?;
        let period = self.config.fundamental_freq.recip();
        for device in &mut self.veriloga_nonlinear_devices {
            device.fix_turns(&waves, period)?;
        }
        Ok(())
    }

    /// Take each `idtmod` phase's whole turns per period from `state`, a
    /// solved orbit an analysis linearizes about without solving it again.
    pub(crate) fn adopt_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        self.kept_small_signal_spectra = None;
        let period = self.config.fundamental_freq.recip();
        let nodes = self.num_nodes;
        let mean = |row: usize| {
            state
                .mna_branch_currents
                .get(row.checked_sub(nodes)?)?
                .first()
                .map(|coefficient| coefficient.re)
        };
        for device in &mut self.veriloga_nonlinear_devices {
            device.adopt_turns(mean, period)?;
        }
        Ok(())
    }

    /// Refuse an `idtmod` whose equations jump where its phase wraps on the
    /// solved orbit (see [`HbVerilogADevice::check_wrap_jumps`]).
    pub(super) fn check_wrap_jumps(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        let frequency = self.config.fundamental_freq;
        let spectra: Vec<&[Complex64]> = state
            .x
            .iter()
            .chain(&state.mna_branch_currents)
            .map(Vec::as_slice)
            .collect();
        let at = |time: Value| -> Vec<Value> {
            spectra
                .iter()
                .map(|spectrum| primitive_value(spectrum, time * frequency))
                .collect()
        };
        let grid = (frequency.recip(), self.fft.size());
        let tolerances = (
            self.config.tolerance,
            self.config.abstol,
            self.voltage_abstol,
        );
        let nodes = self.num_nodes;
        for device in &mut self.veriloga_nonlinear_devices {
            device.check_wrap_jumps(&at, grid, tolerances, nodes)?;
        }
        Ok(())
    }

    /// The Newton correction of a solve that carries `idtmod` phases.
    ///
    /// A phase's DC row holds its input's mean at the rate of its whole
    /// turns, and nothing else fixes the phase itself, its output's DC term.
    /// Where the circuit feeds the phase back, that row fixes it; where
    /// nothing does, moving the phase moves nothing the row reads, and the
    /// Jacobian is singular. So the step is solved with every phase held, and
    /// each phase is then moved as far as its own row asks through the
    /// column of the held system's inverse that moves it alone: a bordered
    /// solve, whose pivot for a phase is how far moving it moves its input's
    /// mean. A phase a whole turn of which moves that mean by less than the
    /// row's own convergence test, `reltol` of its input's largest
    /// coefficient plus `abstol`, has no pivot. It stays where the solve
    /// has it, as shooting holds a free phase, and its row closes only where
    /// the circuit already runs its input's mean at the rate.
    pub(super) fn wrapped_newton_correction(
        &mut self,
        state: &HbSolverState,
        gmin: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Result<HbNewtonStep, HbError>, HbError> {
        if !self.config.use_exact_jacobian {
            return Err(HbError::InvalidCircuit(
                "harmonic balance carries an `idtmod` phase only on its exact Jacobian, which \
                 this run turns off"
                    .into(),
            ));
        }
        let phases: Vec<WrappedPhase> = self
            .veriloga_nonlinear_devices
            .iter()
            .flat_map(HbVerilogADevice::wrapped_phases)
            .collect();
        let held: Vec<usize> = phases.iter().map(|phase| phase.output).collect();
        self.hold_wrapped_phases(&phases, true);
        let mut solved =
            self.solve_jacobian_system_exact(state, gmin, ExactRhs::Held(&held), abort);
        let mut columns = Vec::with_capacity(phases.len());
        for phase in &phases {
            if solved.is_err() {
                break;
            }
            match self.solve_jacobian_system_exact(state, gmin, ExactRhs::Unit(phase.output), abort)
            {
                Ok(column) => columns.push(column),
                Err(error) => solved = Err(error),
            }
        }
        self.hold_wrapped_phases(&phases, false);
        let mut step = match solved {
            Ok(step) => step,
            Err(error) => return Ok(Err(error)),
        };
        let nodes = self.num_nodes;
        let read = |step: &HbNewtonStep, row: usize| {
            if row < nodes {
                step.node_voltages[row][0].re
            } else {
                step.branch_currents[row - nodes][0].re
            }
        };
        let add = |step: &mut HbNewtonStep, column: &HbNewtonStep, scale: Value| {
            for (target, source) in step
                .node_voltages
                .iter_mut()
                .chain(step.branch_currents.iter_mut())
                .zip(column.node_voltages.iter().chain(&column.branch_currents))
            {
                for (value, moved) in target.iter_mut().zip(source) {
                    *value += moved * scale;
                }
            }
        };
        // Scale each column to move its own phase by one.
        for (column, phase) in columns.iter_mut().zip(&phases) {
            let pivot = read(column, phase.output);
            if pivot == 0.0 || !pivot.is_finite() {
                return Ok(Err(HbError::SingularMatrix));
            }
            let mut unit = HbNewtonStep {
                node_voltages: column
                    .node_voltages
                    .iter()
                    .map(|row| vec![Complex64::ZERO; row.len()])
                    .collect(),
                branch_currents: column
                    .branch_currents
                    .iter()
                    .map(|row| vec![Complex64::ZERO; row.len()])
                    .collect(),
            };
            add(&mut unit, column, pivot.recip());
            *column = unit;
        }
        let (reltol, abstol) = (self.config.tolerance, self.config.abstol);
        let closed: Vec<usize> = (0..phases.len())
            .filter(|&index| {
                let phase = &phases[index];
                let peak = state.mna_branch_currents[phase.input - nodes]
                    .iter()
                    .map(|value| value.norm())
                    .fold(0.0, Value::max);
                read(&columns[index], phase.input).abs() * phase.modulus > reltol * peak + abstol
            })
            .collect();
        // The closed phases move together so that each row's step takes its
        // input's mean onto the rate: the residual of the row is the rate
        // less the mean.
        let size = closed.len();
        let mut system: Vec<Vec<Value>> = closed
            .iter()
            .map(|&row| {
                let phase = &phases[row];
                let mut equation: Vec<Value> = closed
                    .iter()
                    .map(|&column| read(&columns[column], phase.input))
                    .collect();
                equation.push(
                    state.mna_branch_residual[phase.output - nodes][0].re
                        - read(&step, phase.input),
                );
                equation
            })
            .collect();
        for pivot in 0..size {
            let Some(best) = (pivot..size)
                .max_by(|&a, &b| system[a][pivot].abs().total_cmp(&system[b][pivot].abs()))
            else {
                break;
            };
            if system[best][pivot] == 0.0 {
                return Ok(Err(HbError::SingularMatrix));
            }
            system.swap(pivot, best);
            for row in pivot + 1..size {
                let (upper, lower) = system.split_at_mut(row);
                let (source, target) = (&upper[pivot], &mut lower[0]);
                let factor = target[pivot] / source[pivot];
                for (value, &held) in target[pivot..].iter_mut().zip(&source[pivot..]) {
                    *value -= factor * held;
                }
            }
        }
        let mut moves = vec![0.0; size];
        for row in (0..size).rev() {
            let known: Value = (row + 1..size)
                .map(|column| system[row][column] * moves[column])
                .sum();
            moves[row] = (system[row][size] - known) / system[row][row];
        }
        for (&index, &distance) in closed.iter().zip(&moves) {
            add(&mut step, &columns[index], distance);
        }
        Ok(Ok(step))
    }

    /// Hold each `idtmod` phase in the periodic networks (its DC row fixes
    /// its output, as an `idt`'s does), or give each its row back (its DC
    /// row holds its input's mean).
    fn hold_wrapped_phases(&mut self, phases: &[WrappedPhase], held: bool) {
        for network in &mut self.exact_periodic_networks {
            if let ExactPeriodicNetwork::VerilogAOperator {
                input,
                output,
                transfer,
                ..
            } = network
                && phases
                    .iter()
                    .any(|phase| phase.input == *input && phase.output == *output)
            {
                *transfer = if held {
                    HbOperatorTransfer::Integral
                } else {
                    HbOperatorTransfer::MeanFreeIntegral
                };
            }
        }
    }

    /// The refusal for an `idtmod` phase whose input's mean is off the rate
    /// of its whole turns: what its integral gains over the period, the mean
    /// times the period, misses those turns by more than `reltol` of the
    /// integral's peak over the period plus the absolute tolerance, the test
    /// the transient applies to the integral. `None` when every phase closes.
    pub(super) fn wrapped_turns_refusal(&mut self, state: &HbSolverState) -> Option<HbError> {
        let phases: Vec<_> = self
            .veriloga_nonlinear_devices
            .iter()
            .flat_map(HbVerilogADevice::wrapped_phases)
            .collect();
        let period = self.config.fundamental_freq.recip();
        let nodes = self.num_nodes;
        for phase in phases {
            let mean = state
                .mna_branch_currents
                .get(phase.input - nodes)?
                .first()?
                .re;
            let output = self
                .fft
                .to_time_domain(state.mna_branch_currents.get(phase.output - nodes)?);
            let count = output.len();
            let start = *output.first()?;
            let peak = output
                .iter()
                .enumerate()
                .map(|(sample, value)| {
                    phase
                        .rate
                        .mul_add(period * sample as Value / count as Value, *value)
                        .abs()
                })
                .fold(phase.rate.mul_add(period, start).abs(), Value::max);
            let closure = (mean - phase.rate).abs() * period;
            if closure > self.config.tolerance * peak + self.voltage_abstol {
                let turns = mean * period / phase.modulus;
                // Enough decimals that a count a hair off a whole number
                // does not print as one.
                let count = (1..=9)
                    .map(|decimals| format!("{turns:.decimals$}"))
                    .find(|text| {
                        text.parse::<Value>()
                            .is_ok_and(|value| value.fract() != 0.0)
                    })
                    .unwrap_or_else(|| format!("{turns}"));
                return Some(HbError::InvalidCircuit(format!(
                    "idtmod in '{}' turns {count} times in one period of the {} fundamental, so \
                     its phase cannot repeat at that fundamental. Choose a fundamental whose \
                     period holds a whole number of its turns.",
                    phase.instance,
                    hertz(self.config.fundamental_freq)
                )));
            }
        }
        None
    }
}

/// A frequency as a message writes it: `100 kHz`.
fn hertz(value: Value) -> String {
    const PREFIXES: [(Value, &str); 5] =
        [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k"), (1.0, "")];
    let (scale, prefix) = PREFIXES
        .into_iter()
        .find(|(scale, _)| value.abs() >= *scale * (1.0 - 1e-12))
        .unwrap_or((1.0, ""));
    let digits = format!("{:.6}", value / scale);
    let digits = digits.trim_end_matches('0').trim_end_matches('.');
    format!("{digits} {prefix}Hz")
}
