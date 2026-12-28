//! Phases that wrap: integrals an orbit repeats after whole turns.
//!
//! An `idtmod` whose integral `θ` advances `k` whole moduli in a period is
//! carried by its input `u` and by `y`, the periodic part of its integral:
//! `θ(t) = k·M·t/T + y(t)`. Its DC row holds the input's mean at `k·M/T`. A
//! solve fixes `k` from the state it starts at, moves each phase only through
//! what the circuit makes of it, and refuses an orbit whose phase does not
//! close or whose equations see the wrap itself.
//!
//! The phases are Verilog-A's, which each instance carries among its operator
//! sites, and those of the behavioural sources, which are carried here.

use super::integrals::prescribed::primitive_value;
use super::newton::{ExactRhs, HbNewtonStep};
use super::*;
use crate::analysis::whole_turns::{self, phase_moves};
use crate::device::behavioral::{BehavioralFqPoint, BehavioralPhase};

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

/// An `idtmod` phase of a behavioural source as the solver carries it.
#[derive(Debug, Clone)]
pub(super) struct BehavioralPhasePorts {
    phase: BehavioralPhase,
    /// Zero-based augmented rows of its input and of its integral's periodic
    /// part.
    input: usize,
    output: usize,
    wrap: Wrap,
    /// Whether the samples are the DC operating point, where nothing turns.
    operating_point: bool,
}

impl BehavioralPhasePorts {
    fn rate(&self) -> Value {
        if self.operating_point {
            0.0
        } else {
            self.wrap.rate
        }
    }
}

impl HbSolver {
    /// Whether the circuit has an `idtmod` phase.
    pub(super) fn has_wrapped_phases(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return true;
        }
        !self.behavioral_phases.is_empty()
    }

    pub(super) fn wrapped_phases(&self) -> Vec<WrappedPhase> {
        let behavioral = self.behavioral_phases.iter().map(|ports| WrappedPhase {
            input: ports.input,
            output: ports.output,
            modulus: ports.wrap.modulus,
            rate: ports.wrap.rate,
            instance: ports.phase.source.clone(),
        });
        #[cfg(feature = "veriloga")]
        let behavioral = self
            .veriloga_nonlinear_devices
            .iter()
            .flat_map(HbVerilogADevice::wrapped_phases)
            .chain(behavioral);
        behavioral.collect()
    }

    /// The branch position of the first behavioural phase's input, after the
    /// capacitor rates.
    pub(super) fn behavioral_phase_input_start(&self) -> usize {
        self.capacitor_rate_start() + self.periodic_capacitors.len()
    }

    /// Carry each phase of the registered behavioural sources by its input
    /// and its integral's periodic part, tied at every harmonic.
    pub(super) fn bind_behavioral_phases(&mut self) -> Result<(), HbError> {
        let bound = std::mem::take(&mut self.behavioral_phases);
        self.exact_periodic_networks.retain(|network| {
            !matches!(
                network,
                ExactPeriodicNetwork::StatefulOperator { output, .. }
                    if bound.iter().any(|ports| ports.output == *output)
            )
        });
        let integrals = self.num_nodes + self.physical_branch_count();
        let inputs = self.num_nodes + self.behavioral_phase_input_start();
        for (index, phase) in self.behavioral_sources.phases().into_iter().enumerate() {
            let ports = BehavioralPhasePorts {
                input: inputs + index,
                output: integrals + phase.coordinate,
                wrap: Wrap {
                    modulus: phase.modulus,
                    // The integral leaves the initial value out.
                    offset: -phase.initial,
                    rate: 0.0,
                },
                operating_point: false,
                phase,
            };
            self.try_add_exact_periodic_network(ExactPeriodicNetwork::StatefulOperator {
                name: ports.phase.input_name(),
                input: ports.input,
                output: ports.output,
                transfer: HbOperatorTransfer::MeanFreeIntegral,
            })?;
            self.behavioral_phases.push(ports);
        }
        Ok(())
    }

    pub(super) fn set_behavioral_operating_point(&mut self, operating_point: bool) {
        for ports in &mut self.behavioral_phases {
            ports.operating_point = operating_point;
        }
    }

    /// For each integral of the behavioural sources, the unknown that holds
    /// its input if it is a phase. Empty when none is.
    pub(super) fn behavioral_phase_inputs(&self) -> Vec<Option<usize>> {
        if self.behavioral_phases.is_empty() {
            return Vec::new();
        }
        let mut inputs = vec![None; self.behavioral_sources.integral_count()];
        for ports in &self.behavioral_phases {
            inputs[ports.phase.coordinate] = Some(ports.input);
        }
        inputs
    }

    /// Give each phase in `inputs`, the unknowns at `time`, its whole turns.
    pub(super) fn add_behavioral_turns(&self, inputs: &mut [Value], time: Value) {
        for ports in &self.behavioral_phases {
            inputs[ports.output] = ports.rate().mul_add(time, inputs[ports.output]);
        }
    }

    /// The DC row of each phase holds its input's mean at the rate of its
    /// turns, and at the operating point its integral at zero.
    pub(super) fn stamp_behavioral_turns(&self, f: &mut native_bjt::NativeStamp) {
        use crate::device::MatrixStamper;
        for ports in &self.behavioral_phases {
            f.stamp_rhs(ports.output + 1, ports.rate());
        }
    }

    /// Fix each behavioural phase's turns from `waves`, every unknown's
    /// samples over `period` where the solve starts: its input's mean there,
    /// with each phase handed its periodic part alone.
    fn fix_behavioral_turns(&mut self, waves: &[Vec<Value>], period: Value) -> Result<(), HbError> {
        if self.behavioral_phases.is_empty() {
            return Ok(());
        }
        let integrals = self.num_nodes + self.physical_branch_count();
        let count = waves.first().map_or(0, Vec::len);
        let rates = self
            .behavioral_sources
            .prescribed_integral_rates()
            .map_err(HbError::InvalidCircuit)?;
        let mut sums = vec![0.0; self.behavioral_phases.len()];
        let times = (0..count).map(|sample| period * sample as Value / count as Value);
        for (sample, time) in times.enumerate() {
            for (ports, sum) in self.behavioral_phases.iter().zip(&mut sums) {
                *sum += rates[ports.phase.coordinate]
                    .sample_with_coordinates(
                        time,
                        &[],
                        |integral| waves[integrals + integral][sample],
                        |unknown| waves[unknown][sample],
                    )
                    .map_err(HbError::InvalidCircuit)?;
            }
        }
        for (ports, sum) in self.behavioral_phases.iter_mut().zip(sums) {
            ports.wrap.turn_at(sum / count.max(1) as Value, period);
        }
        Ok(())
    }

    /// Refuse a behavioural source whose value, or the input of any of its
    /// integrals, jumps where its phase wraps: at each wrap on the orbit both
    /// sides must agree within `reltol` of the larger plus the absolute
    /// tolerance of the quantity.
    fn check_behavioral_wrap_jumps(
        &self,
        at: &dyn Fn(Value) -> Vec<Value>,
        grid: (Value, usize),
        (reltol, current_abstol, voltage_abstol): (Value, Value, Value),
    ) -> Result<(), HbError> {
        for ports in &self.behavioral_phases {
            for time in ports.wrap.crossings(|time| at(time)[ports.output], grid) {
                let mut inputs = at(time);
                self.add_behavioral_turns(&mut inputs, time);
                let point = BehavioralFqPoint {
                    inputs: &inputs,
                    time,
                    num_nodes: self.num_nodes,
                    unknowns: inputs.len(),
                    integral_start: self.num_nodes + self.physical_branch_count(),
                    prescribed_integrals: &[],
                    phase_inputs: &[],
                };
                let quantities = self
                    .behavioral_sources
                    .phase_sides(&ports.phase, point)
                    .map_err(HbError::InvalidCircuit)?;
                let jumps = quantities.iter().any(|quantity| {
                    let [after, before] = quantity.sides;
                    let abstol = if quantity.voltage {
                        voltage_abstol
                    } else {
                        current_abstol
                    };
                    (after - before).abs() > reltol * after.abs().max(before.abs()) + abstol
                });
                if jumps {
                    return Err(HbError::InvalidCircuit(format!(
                        "the value of behavioral source '{}' jumps where the phase of its \
                         idtmod() wraps, and no spectrum holds a jump. Use the phase inside a \
                         function that is continuous across the wrap, such as \
                         sin(2*pi*idtmod(...)).",
                        ports.phase.source
                    )));
                }
            }
        }
        Ok(())
    }

    /// Fix each `idtmod` phase's whole turns per period from the state the
    /// periodic solve starts from.
    pub(super) fn fix_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self.has_wrapped_phases() {
            return Ok(());
        }
        let waves = self.native_state_waveforms(state)?;
        let period = self.config.fundamental_freq.recip();
        #[cfg(feature = "veriloga")]
        for device in &mut self.veriloga_nonlinear_devices {
            device.fix_turns(&waves, period)?;
        }
        self.fix_behavioral_turns(&waves, period)
    }

    /// Take each `idtmod` phase's whole turns per period from `state`, a
    /// solved orbit an analysis linearizes about without solving it again. An
    /// orbit from the time domain may hold a sawtooth, which has no spectrum
    /// to linearize, so the wraps are checked here too.
    pub(crate) fn adopt_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self.has_wrapped_phases() {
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
        #[cfg(feature = "veriloga")]
        for device in &mut self.veriloga_nonlinear_devices {
            device.adopt_turns(mean, period)?;
        }
        for ports in &mut self.behavioral_phases {
            let mean = mean(ports.input).ok_or_else(|| {
                HbError::InvalidCircuit(format!(
                    "the orbit holds no value for the input of idtmod() in behavioral source '{}'",
                    ports.phase.source
                ))
            })?;
            ports.wrap.turn_at(mean, period);
        }
        self.check_wrap_jumps(state)
    }

    /// Refuse an `idtmod` whose equations jump where its phase wraps on the
    /// solved orbit (see [`HbVerilogADevice::check_wrap_jumps`]).
    pub(super) fn check_wrap_jumps(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self.has_wrapped_phases() {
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
        #[cfg(feature = "veriloga")]
        {
            let nodes = self.num_nodes;
            for device in &mut self.veriloga_nonlinear_devices {
                device.check_wrap_jumps(&at, grid, tolerances, nodes)?;
            }
        }
        self.check_behavioral_wrap_jumps(&at, grid, tolerances)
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
    /// the circuit already runs its input's mean at the rate. Phases whose
    /// inputs run together move together (see [`phase_moves`]).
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
        let phases = self.wrapped_phases();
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
        let tolerances: Vec<Value> = phases
            .iter()
            .map(|phase| {
                let peak = state.mna_branch_currents[phase.input - nodes]
                    .iter()
                    .map(|value| value.norm())
                    .fold(phase.rate.abs(), Value::max);
                reltol * peak + abstol
            })
            .collect();
        let gains: Vec<Vec<Value>> = phases
            .iter()
            .map(|phase| {
                columns
                    .iter()
                    .map(|column| read(column, phase.input))
                    .collect()
            })
            .collect();
        // Each row's step takes its input's mean onto the rate: the residual
        // of the row is the rate less the mean.
        let wanted: Vec<Value> = phases
            .iter()
            .map(|phase| {
                state.mna_branch_residual[phase.output - nodes][0].re - read(&step, phase.input)
            })
            .collect();
        let moduli: Vec<Value> = phases.iter().map(|phase| phase.modulus).collect();
        let moves = phase_moves(&gains, &wanted, &moduli, &tolerances);
        for (column, &distance) in columns.iter().zip(&moves) {
            if distance != 0.0 {
                add(&mut step, column, distance);
            }
        }
        Ok(Ok(step))
    }

    /// Hold each `idtmod` phase in the periodic networks (its DC row fixes
    /// its output, as an `idt`'s does), or give each its row back (its DC
    /// row holds its input's mean).
    fn hold_wrapped_phases(&mut self, phases: &[WrappedPhase], held: bool) {
        for network in &mut self.exact_periodic_networks {
            if let ExactPeriodicNetwork::StatefulOperator {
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
    /// the transient applies to the integral. `None` when every phase closes,
    /// and of a phase whose input a failed solve never brought to what the
    /// circuit makes of it: its mean counts no turns.
    pub(super) fn wrapped_turns_refusal(&mut self, state: &HbSolverState) -> Option<HbError> {
        let phases = self.wrapped_phases();
        let period = self.config.fundamental_freq.recip();
        let nodes = self.num_nodes;
        for phase in phases {
            let input = state.mna_branch_currents.get(phase.input - nodes)?;
            let mean = input.first()?.re;
            let peak = input.iter().map(|value| value.norm()).fold(0.0, Value::max);
            let unsolved = state
                .mna_branch_residual
                .get(phase.input - nodes)?
                .first()?
                .norm();
            if unsolved > self.config.tolerance * peak + self.config.abstol {
                continue;
            }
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
                return Some(HbError::InvalidCircuit(whole_turns::refusal(
                    &format!("idtmod in '{}'", phase.instance),
                    turns,
                    self.config.fundamental_freq,
                )));
            }
        }
        None
    }
}
