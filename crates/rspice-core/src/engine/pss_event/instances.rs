//! Runtime Verilog-A instances in the period map's recurrence
//! ([`super::variational`]).
//!
//! An instance is a memoryless network of the circuit's unknowns and its
//! operators' outputs ([`crate::device::veriloga::framed`]). The charges its
//! equations store are part of the recurrence's `C`, as a capacitor's are,
//! and each output the equations cannot hold as a charge is an unknown `y`
//! with a row of its own:
//!
//! - an `idt` or `idtmod` of `u`: `dy/dt − u(x, y) = 0`;
//! - a `ddt` of `u` that is no charge's derivative: `du(x, y)/dt − y = 0`;
//! - a `laplace_*` filter of `u`, whose input and states `s` are unknowns
//!   too: `u − u(x, y) = 0`, `ds/dt − A·s − B·u = 0`, `y − C·s − D·u = 0`;
//! - a `zi_*` filter of `u`, whose input and new sample are unknowns too, and
//!   whose last inputs and outputs the steps hold ([`HeldMove`]).
//!
//! The companion each step integrated the circuit's charges on integrates
//! these too, which every step is held to. An `idtmod`'s unknown is its
//! unwrapped integral: between wraps it moves as its wrapped value does, and
//! the instance's equations must not see the wrap.
//!
//! **The state.** Event shooting takes each `ddt` slot's charge as a
//! coordinate of its own, which a segment starts from as the coordinates
//! give it and not as the solution does. So a period starts with the
//! instance's rows charged by its slots, `W·δq`, and ends with each slot at
//! the charge the end's unknowns give it, `D·δx`. An `idt`'s slot is its
//! unknown, and so is each state of a filter.
//!
//! A real variable the instance keeps unchanged over the period (a gain an
//! `@(initial_step)` sets) is a coordinate too: an unknown `r` with
//! `dr/dt = 0`.
//!
//! The period that holds every switch to its instant ([`super::pac`]) takes
//! the same rows, on its own steps.

use super::basis::ShootingBasis;
use crate::engine::Engine;
#[cfg(feature = "veriloga")]
use crate::engine::SimulationError;
#[cfg(feature = "veriloga")]
use crate::engine::transient::device_noise::processes::{
    CollectedNoiseProcess, collect_runtime_orbit_noise,
};
use crate::engine::transient::state_capture::{AcceptedStep, CapturedTransientState};
use crate::{CircuitData, Value};

#[cfg(feature = "veriloga")]
mod veriloga;
#[cfg(feature = "veriloga")]
use veriloga::Instance;

/// Why the recurrence does not state a period: what a Verilog-A instance
/// does, when that is the reason.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Declined(pub(super) Option<Obstacle>);

/// What a Verilog-A instance does that the recurrence cannot carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Obstacle {
    pub(super) instance: String,
    /// A sentence that names the instance, short of its full stop.
    pub(super) sentence: String,
}

/// What the instances add to an accepted point's operators.
#[derive(Default)]
pub(super) struct Stamped {
    /// Their unknowns' values.
    pub(super) unknowns: Vec<Value>,
    pub(super) g: Vec<(usize, usize, Value)>,
    /// The part of `C` a period's start takes from its unknowns: the unit
    /// charge of each integral and of each state of a filter.
    pub(super) integrals: Vec<(usize, usize, Value)>,
    /// The part it takes from the `ddt` slots: the charges of the equations.
    pub(super) charges: Vec<(usize, usize, Value)>,
    /// What the step to the point does to each value they hold, in order.
    pub(super) held: Vec<HeldMove>,
    /// How fast the balance of a row moves with time alone, as the step's end
    /// moves: a filter's output on a ramp.
    pub(super) rates: Vec<(usize, Value)>,
}

/// What a step does to a value an instance holds from one of its samples to
/// the next.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct HeldMove {
    /// The held value whose place it takes over, by its place among them.
    pub(super) from: Option<usize>,
    /// The unknown at the step's end it takes instead, where that is a
    /// sample.
    pub(super) takes: Option<usize>,
    /// What a unit of it at the step's start adds to the balance of each row
    /// at the step's end.
    pub(super) enters: Vec<(usize, Value)>,
    /// Whether the step ends at a sample the output jumps at.
    pub(super) jumps: bool,
    /// The unknown that is the input of the filter whose sample the step ends
    /// at, beside the first of that filter's values.
    pub(super) samples: Option<usize>,
}

#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
impl HeldMove {
    /// The value at `place`, over a step that moves none.
    fn stays(place: usize) -> Self {
        Self {
            from: Some(place),
            takes: None,
            enters: Vec::new(),
            jumps: false,
            samples: None,
        }
    }
}

/// How a coordinate of `z` that an instance holds meets the recurrence.
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(super) enum SlotMap {
    /// It is this unknown.
    Unknown(usize),
    /// It is a `ddt`'s charge.
    Charge {
        /// The charge a unit of it puts on each row where a period starts.
        enters: Vec<(usize, Value)>,
        /// Its partials in the unknowns where a period ends.
        reads: Vec<(usize, Value)>,
    },
    /// It is a value the steps hold, by its place among the instances'.
    Held(usize),
}

/// How far a carried instance's equations may move where an `idtmod` wraps
/// for a step not to see it: the traversal's own relative tolerance and its
/// absolute ones of a current and a voltage.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
pub(super) struct StepTolerances {
    pub(super) relative: Value,
    pub(super) current: Value,
    pub(super) voltage: Value,
}

impl StepTolerances {
    /// The tolerances of the traversals `engine` runs.
    pub(super) fn of(engine: &Engine) -> Self {
        let newton = &engine.config.convergence_config;
        Self {
            relative: newton.voltage_reltol,
            current: newton.current_abstol,
            voltage: newton.voltage_abstol,
        }
    }
}

/// A build without Verilog-A carries none.
#[cfg(not(feature = "veriloga"))]
enum Instance {}

#[cfg(not(feature = "veriloga"))]
impl Instance {
    fn all(
        _start: &CapturedTransientState,
        _basis: &ShootingBasis,
        _interval: Value,
        _tolerances: StepTolerances,
    ) -> Result<Vec<Self>, Declined> {
        Ok(Vec::new())
    }

    fn unknowns(&self) -> usize {
        match *self {}
    }

    fn held(&self) -> usize {
        match *self {}
    }

    fn samplers(&self) -> std::iter::Empty<(usize, String)> {
        match *self {}
    }

    fn positions(&self, _add: &mut dyn FnMut(usize, usize)) {
        match *self {}
    }

    fn stamp(
        &mut self,
        _time: Value,
        _circuit: &CircuitData,
        _solution: &[Value],
        _step: Option<&AcceptedStep>,
        _stamped: &mut Stamped,
    ) -> Result<(), Declined> {
        match *self {}
    }

    fn slots(&self) -> Result<Vec<SlotMap>, Declined> {
        match *self {}
    }

    fn filter_inputs(
        &mut self,
        _circuit: &CircuitData,
        _solution: &[Value],
        _inputs: &mut Vec<Value>,
    ) -> Result<(), Declined> {
        match *self {}
    }

    fn constants(&self) -> std::iter::Empty<usize> {
        match *self {}
    }

    fn rates(&self) -> std::iter::Empty<usize> {
        match *self {}
    }
}

/// The instances one traversal's recurrence carries, in `z`'s order.
pub(super) struct Instances {
    list: Vec<Instance>,
}

impl Instances {
    /// Whether the recurrence carries every runtime Verilog-A instance of
    /// `circuit`, as far as their modules say; or why not.
    pub(super) fn admits(circuit: &CircuitData) -> Result<(), Declined> {
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices().iter() {
            Instance::admits(device)?;
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = circuit;
        Ok(())
    }

    /// The instances of the traversal that leaves `start`, their charges
    /// read over `interval`, about one step.
    pub(super) fn of(
        start: &CapturedTransientState,
        basis: &ShootingBasis,
        interval: Value,
        tolerances: StepTolerances,
    ) -> Result<Self, Declined> {
        Self::admits(&start.circuit)?;
        Ok(Self {
            list: Instance::all(start, basis, interval, tolerances)?,
        })
    }

    /// The circuit's rows that hold a charge of an instance where `start`
    /// stands, with the output of every filter held there.
    pub(super) fn charged_rows(
        start: &CapturedTransientState,
        basis: &ShootingBasis,
        interval: Value,
        tolerances: StepTolerances,
    ) -> Result<Vec<usize>, Declined> {
        let mut instances = Self {
            list: Instance::all(start, basis, interval, tolerances)?,
        };
        let stamped = instances.stamp(start.time, &start.circuit, &start.solution, None)?;
        // The part of an equation that holds no charge is listed twice, and
        // cancels to the rounding of the two.
        let mut sums = std::collections::BTreeMap::<(usize, usize), (Value, Value)>::new();
        for &(row, col, value) in &stamped.charges {
            let (sum, size) = sums.entry((row, col)).or_default();
            *sum += value;
            *size += value.abs();
        }
        Ok(sums
            .into_iter()
            .filter(|&((row, _), (sum, size))| {
                row < start.solution.len() && sum.abs() > 16.0 * Value::EPSILON * size
            })
            .map(|((row, _), _)| row)
            .collect())
    }

    /// The absolute tolerances of each filter's input and output, in `z`'s
    /// order: what the absolute tolerances of the circuit's voltages and
    /// currents leave the input, and that times the most the filter amplifies
    /// `frequencies`. An input whose slopes are not known is taken as one
    /// voltage.
    pub(super) fn filter_tolerances(
        start: &CapturedTransientState,
        basis: &ShootingBasis,
        interval: Value,
        tolerances: StepTolerances,
        frequencies: &[Value],
    ) -> Vec<(Value, Value)> {
        let count = basis.filter_outputs().count();
        if count == 0 {
            return Vec::new();
        }
        let inputs = Instance::all(start, basis, interval, tolerances)
            .and_then(|mut list| {
                let mut inputs = Vec::with_capacity(count);
                for instance in &mut list {
                    instance.filter_inputs(&start.circuit, &start.solution, &mut inputs)?;
                }
                Ok(inputs)
            })
            .ok()
            .filter(|inputs| inputs.len() == count)
            .unwrap_or_else(|| vec![0.0; count]);
        inputs
            .into_iter()
            .zip(basis.filter_gains(&start.circuit, frequencies))
            .map(|(input, gain)| {
                let input = if input > 0.0 {
                    input
                } else {
                    tolerances.voltage
                };
                (input, input * if gain > 0.0 { gain } else { 1.0 })
            })
            .collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// How many unknowns they add to the circuit's.
    pub(super) fn unknowns(&self) -> usize {
        self.list.iter().map(Instance::unknowns).sum()
    }

    /// How many values they hold from one sample to the next.
    pub(super) fn held(&self) -> usize {
        self.list.iter().map(Instance::held).sum()
    }

    /// Each `zi_*` filter's input, by its unknown, and what a sentence calls
    /// the filter.
    pub(super) fn samplers(&self) -> Vec<(usize, String)> {
        self.list.iter().flat_map(Instance::samplers).collect()
    }

    /// Every entry their operators may fill.
    pub(super) fn positions(&self) -> Vec<(usize, usize)> {
        let mut positions = Vec::new();
        for instance in &self.list {
            instance.positions(&mut |row, col| positions.push((row, col)));
        }
        positions
    }

    /// What they add to the operators of the point accepted at `time`, whose
    /// circuit and solution are `circuit` and `solution` and which `step`
    /// reached.
    pub(super) fn stamp(
        &mut self,
        time: Value,
        circuit: &CircuitData,
        solution: &[Value],
        step: Option<&AcceptedStep>,
    ) -> Result<Stamped, Declined> {
        let mut stamped = Stamped::default();
        for instance in &mut self.list {
            instance.stamp(time, circuit, solution, step, &mut stamped)?;
        }
        Ok(stamped)
    }

    /// Their unknowns that nothing moves over the period.
    pub(super) fn constants(&self) -> Vec<usize> {
        self.list.iter().flat_map(Instance::constants).collect()
    }

    /// Their unknowns that are the rate of a `ddt`.
    pub(super) fn rates(&self) -> Vec<usize> {
        self.list.iter().flat_map(Instance::rates).collect()
    }

    /// Every noise process of theirs at the point [`Self::stamp`] last read,
    /// whose circuit and solution are `circuit` and `solution`. A process that
    /// enters the input of an operator whose output is an unknown is injected
    /// at that unknown's row.
    #[cfg(feature = "veriloga")]
    pub(super) fn noise(
        &self,
        circuit: &CircuitData,
        solution: &[Value],
    ) -> Result<Vec<CollectedNoiseProcess>, SimulationError> {
        let mut measured = vec![None; circuit.veriloga_devices().iter().count()];
        for instance in &self.list {
            instance.noise(circuit, solution, &mut measured)?;
        }
        let mut processes = Vec::new();
        collect_runtime_orbit_noise(circuit, &measured, 1.0, &mut processes)?;
        Ok(processes)
    }

    /// How each of their coordinates of `z` meets the recurrence, in order,
    /// with the period's end where [`Self::stamp`] last read them.
    pub(super) fn slots(&self) -> Result<Vec<SlotMap>, Declined> {
        let mut slots = Vec::new();
        for instance in &self.list {
            slots.extend(instance.slots()?);
        }
        Ok(slots)
    }
}
