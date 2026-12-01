//! The energy ledger a transient keeps when its deck asks for an efficiency report: each
//! device's energy over the run, from the voltages and currents at its terminals at every
//! accepted point.
//!
//! A device's terminal currents are the ones Kirchhoff's current law sums at the accepted
//! solution, read as the run's own current outputs read them: a solved branch unknown, or the
//! current the device's companion carries at that point. Its power is the sum over its terminals
//! of each one's voltage times the current into it. A device's builder-made series resistances
//! are accounted under the device, and a state that is not an electrical node carries no power.
//!
//! A step adds each terminal's energy as the step's own integration rule balances it. A
//! trapezoidal step adds the terminal's mean voltage times its mean current times the step, so
//! a capacitor or inductor gains exactly the change in its CV^2/2 or LI^2/2, where the trapezoid
//! of the power products would add an error at every step a switching edge leaves unresolved. A
//! backward-Euler step, as the step leaving a breakpoint takes, holds the end point's voltage and
//! current over the step, so a source's jump at the breakpoint is in force across it. Either
//! rule is bilinear in the voltages and currents of the step's two points, and so keeps the
//! devices' energies summing to zero, by Tellegen's theorem. A main current's square is
//! integrated exactly for a current linear over a trapezoidal step and held at the end point's
//! over a backward-Euler step.
//!
//! The cost is bookkeeping: no solve, at each accepted point one pass over the devices.

use std::collections::{HashMap, HashSet};

use super::steady_state::common_period;
use super::*;
use crate::NodeId;
use crate::analysis::transient::TransientSteadyState;
use crate::analysis::transient::energy::{
    EfficiencyWindow, LedgerDevice, LedgerKind, TransientEnergyLedger,
};
use crate::circuit::SteadyDrive;
use crate::netlist::EfficiencyOptions;

/// The device families whose terminal currents the ledger reads, as
/// [`crate::circuit::CircuitData::device_inventory`] names them. A K card has no terminals.
const COVERED_FAMILIES: &[&str] = &[
    "resistor",
    "capacitor",
    "inductor",
    "vsource",
    "isource",
    "vcvs",
    "vccs",
    "cccs",
    "ccvs",
    "bsource",
    "diode",
    "bjt",
    "mosfet",
    "jfet",
    "memristor",
    "vswitch",
    "iswitch",
    "switch",
    "coupling",
];

/// How one part of a device draws its terminal currents.
#[derive(Debug, Clone, Copy)]
enum Tap {
    /// A two-terminal part whose current into its first terminal is a derived branch current.
    Derived {
        pos: NodeId,
        neg: NodeId,
        branch: DerivedTransientBranchCurrent,
    },
    /// A two-terminal part whose current into its first terminal is the solved unknown at
    /// `unknown`.
    Branch {
        pos: NodeId,
        neg: NodeId,
        unknown: usize,
    },
    /// One junction of the native diode at `index`: its conduction current and the
    /// displacement current its companion carried at the accepted point.
    Junction {
        pos: NodeId,
        neg: NodeId,
        index: usize,
    },
    /// The classic MOSFET at `index`: the currents into its drain, gate, source and bulk.
    Mosfet { index: usize },
    /// The bipolar transistor at `index`: the currents into its collector, base, emitter and
    /// substrate, and the base-collector charge outside its base resistance.
    Bjt { index: usize },
    /// The JFET at `index`: the currents into its drain, gate and source.
    Jfet { index: usize },
}

impl Tap {
    /// How many voltage-current pairs the part has: a branch has one, a transistor one per
    /// terminal, and a bipolar transistor one more for its base-collector charge outside its
    /// base resistance.
    fn terminals(&self) -> usize {
        match self {
            Self::Derived { .. } | Self::Branch { .. } | Self::Junction { .. } => 1,
            Self::Mosfet { .. } => 4,
            Self::Bjt { .. } => 5,
            Self::Jfet { .. } => 3,
        }
    }
}

/// One part of a device: the device it is accounted under, how it draws its currents, where its
/// voltage-current pairs start among the meter's, and whether its current adds to the device's
/// main current: a two-terminal device's current, a transistor's drain or collector current.
#[derive(Debug, Clone, Copy)]
struct Part {
    device: usize,
    tap: Tap,
    first: usize,
    main: bool,
}

/// The point a step leaves from: its time, every part's terminal voltages and currents, and
/// each device's main current.
struct Point {
    time: Value,
    terminals: Vec<(Value, Value)>,
    current: Vec<Value>,
}

/// The deck's clock, for the report's last-whole-period window.
#[derive(Debug, Clone, Copy)]
struct Clock {
    period: Value,
    origin: Value,
}

/// A run's energy ledger as it is kept.
pub(super) struct EnergyMeter {
    parts: Vec<Part>,
    ledger: TransientEnergyLedger,
    by_name: HashMap<String, usize>,
    clock: Option<Clock>,
    /// Every part's terminal voltages and currents, and each device's main current, at the
    /// point being taken.
    terminals: Vec<(Value, Value)>,
    current: Vec<Value>,
    /// The same at the point the next step leaves from.
    last: Option<Point>,
    /// Each device's energy and integral of its main current's square so far.
    energy: Vec<Value>,
    current_squared: Vec<Value>,
}

impl EnergyMeter {
    /// The ledger of a run whose deck asks for an efficiency report (`.TRAN ... STEADY`, or
    /// `.OPTIONS EFFINPUT`/`EFFLOAD`); `None` for any other. A deck naming a device the circuit
    /// does not have is refused before it is solved.
    pub(super) fn new(
        netlist: &Netlist,
        circuit: &crate::circuit::CircuitData,
        tstop: Value,
        reltol: Value,
    ) -> Result<Option<Self>, SimulationError> {
        let options = &netlist.options;
        if !options.steady_state.requested && !options.efficiency.requested() {
            return Ok(None);
        }
        let mut meter = Self {
            parts: Vec::new(),
            ledger: TransientEnergyLedger {
                reltol,
                ..TransientEnergyLedger::default()
            },
            by_name: HashMap::new(),
            clock: None,
            terminals: Vec::new(),
            current: Vec::new(),
            last: None,
            energy: Vec::new(),
            current_squared: Vec::new(),
        };
        meter.read_circuit(circuit, tstop);
        for (option, named) in [
            ("EFFINPUT", &options.efficiency.input),
            ("EFFLOAD", &options.efficiency.load),
        ] {
            if let Some(name) = named
                && meter.ledger.device(name).is_none()
            {
                return Err(SimulationError::Circuit(format!(
                    ".OPTIONS {option} names {name}, which is not a device of this circuit."
                )));
            }
        }
        let devices = meter.ledger.devices.len();
        let terminals = meter
            .parts
            .last()
            .map_or(0, |part| part.first + part.tap.terminals());
        meter.terminals = vec![(0.0, 0.0); terminals];
        meter.current = vec![0.0; devices];
        meter.energy = vec![0.0; devices];
        meter.current_squared = vec![0.0; devices];
        meter.ledger.energy = vec![Vec::new(); devices];
        meter.ledger.current_squared = vec![Vec::new(); devices];
        meter.ledger.current = vec![Vec::new(); devices];
        Ok(Some(meter))
    }

    fn device(&mut self, name: &str, kind: LedgerKind, periodic: bool) -> usize {
        let key = name.to_ascii_uppercase();
        if let Some(&index) = self.by_name.get(&key) {
            return index;
        }
        let index = self.ledger.devices.len();
        self.ledger.devices.push(LedgerDevice {
            name: name.to_owned(),
            kind,
            periodic,
        });
        self.by_name.insert(key, index);
        index
    }

    fn part(&mut self, device: usize, tap: Tap, main: bool) {
        let first = self
            .parts
            .last()
            .map_or(0, |part| part.first + part.tap.terminals());
        self.parts.push(Part {
            device,
            tap,
            first,
            main,
        });
    }

    fn read_circuit(&mut self, circuit: &crate::circuit::CircuitData, tstop: Value) {
        let electrical = |node: NodeId| !circuit.non_electrical_state_nodes.contains(&node);
        let unknown = |ordinal: usize| circuit.num_nodes() + ordinal - 1;
        let derived = |kind, index| DerivedTransientBranchCurrent { kind, index };

        let mut periodic = HashSet::new();
        let mut periods = Vec::new();
        let mut origin: Option<Value> = None;
        for (name, drive) in circuit.independent_source_steady_drives() {
            if let SteadyDrive::Periodic {
                periods: more,
                from,
            } = drive
            {
                periodic.insert(name.to_ascii_uppercase());
                periods.extend(more);
                origin = Some(origin.map_or(from, |origin: Value| origin.max(from)));
            }
        }
        self.clock = origin.and_then(|origin| {
            common_period(&periods, tstop - origin).map(|period| Clock { period, origin })
        });
        let repeats = |name: &str| periodic.contains(&name.to_ascii_uppercase());

        let sources = &circuit.voltage_sources;
        for index in 0..sources.names.len() {
            let name = &sources.names[index];
            let device = self.device(name, LedgerKind::VoltageSource, repeats(name));
            let tap = Tap::Branch {
                pos: sources.node_pos[index],
                neg: sources.node_neg[index],
                unknown: unknown(sources.branch_indices[index]),
            };
            self.part(device, tap, true);
        }
        let sources = &circuit.current_sources;
        for index in 0..sources.names.len() {
            let name = &sources.names[index];
            let device = self.device(name, LedgerKind::CurrentSource, repeats(name));
            let tap = Tap::Derived {
                pos: sources.node_pos[index],
                neg: sources.node_neg[index],
                branch: derived(
                    DerivedTransientBranchCurrentKind::IndependentCurrentSource,
                    index,
                ),
            };
            self.part(device, tap, true);
        }
        let resistors = &circuit.resistors;
        for index in 0..resistors.names.len() {
            if resistors.device_owners[index].is_some() {
                continue;
            }
            let device = self.device(&resistors.names[index], LedgerKind::Resistor, false);
            let stamp = resistors.stamps[index];
            let tap = Tap::Derived {
                pos: stamp.pp.row,
                neg: stamp.nn.row,
                branch: derived(DerivedTransientBranchCurrentKind::LinearResistor, index),
            };
            self.part(device, tap, true);
        }
        let resistors = &circuit.resistor_branches;
        for index in 0..resistors.names.len() {
            let device = self.device(&resistors.names[index], LedgerKind::Resistor, false);
            let tap = Tap::Branch {
                pos: resistors.node_pos[index],
                neg: resistors.node_neg[index],
                unknown: unknown(resistors.branch_indices[index]),
            };
            self.part(device, tap, true);
        }
        let capacitors = &circuit.capacitors;
        for index in 0..capacitors.names.len() {
            let stamp = capacitors.stamps[index];
            let (pos, neg) = (stamp.pp.row, stamp.nn.row);
            if !electrical(pos) || !electrical(neg) {
                continue;
            }
            let name = &capacitors.names[index];
            // A device's own output capacitance is named after it, `x1#cout2`.
            let (owner, main) = match name.split_once('#') {
                Some((owner, _)) if capacitors.is_internal(index) => (owner, false),
                _ => (name.as_str(), true),
            };
            let kind = if main {
                LedgerKind::Reactive
            } else {
                LedgerKind::Device
            };
            let device = self.device(owner, kind, false);
            let tap = Tap::Derived {
                pos,
                neg,
                branch: derived(DerivedTransientBranchCurrentKind::LinearCapacitor, index),
            };
            self.part(device, tap, main);
        }
        let inductors = &circuit.inductors;
        for index in 0..inductors.names.len() {
            let device = self.device(&inductors.names[index], LedgerKind::Reactive, false);
            let tap = Tap::Branch {
                pos: inductors.node_pos[index],
                neg: inductors.node_neg[index],
                unknown: unknown(inductors.branch_indices[index]),
            };
            self.part(device, tap, true);
        }
        for (names, node_pos, node_neg, branches) in [
            (
                &circuit.vcvs.names,
                &circuit.vcvs.node_pos,
                &circuit.vcvs.node_neg,
                &circuit.vcvs.branch_indices,
            ),
            (
                &circuit.ccvs.names,
                &circuit.ccvs.node_pos,
                &circuit.ccvs.node_neg,
                &circuit.ccvs.branch_indices,
            ),
        ] {
            for index in 0..names.len() {
                let device = self.device(&names[index], LedgerKind::Device, false);
                let tap = Tap::Branch {
                    pos: node_pos[index],
                    neg: node_neg[index],
                    unknown: unknown(branches[index]),
                };
                self.part(device, tap, true);
            }
        }
        for (names, node_pos, node_neg, kind) in [
            (
                &circuit.vccs.names,
                &circuit.vccs.node_pos,
                &circuit.vccs.node_neg,
                DerivedTransientBranchCurrentKind::VoltageControlledCurrentSource,
            ),
            (
                &circuit.cccs.names,
                &circuit.cccs.node_pos,
                &circuit.cccs.node_neg,
                DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource,
            ),
        ] {
            for index in 0..names.len() {
                let device = self.device(&names[index], LedgerKind::Device, false);
                let tap = Tap::Derived {
                    pos: node_pos[index],
                    neg: node_neg[index],
                    branch: derived(kind, index),
                };
                self.part(device, tap, true);
            }
        }
        for source in &circuit.behavioral_sources.voltage_sources {
            let device = self.device(&source.name, LedgerKind::Device, false);
            let tap = Tap::Branch {
                pos: source.node_pos,
                neg: source.node_neg,
                unknown: unknown(source.branch_ordinal),
            };
            self.part(device, tap, true);
        }
        for (index, source) in circuit
            .behavioral_sources
            .current_sources
            .iter()
            .enumerate()
        {
            let device = self.device(&source.name, LedgerKind::Device, false);
            let tap = Tap::Derived {
                pos: source.node_pos,
                neg: source.node_neg,
                branch: derived(
                    DerivedTransientBranchCurrentKind::BehavioralCurrentSource,
                    index,
                ),
            };
            self.part(device, tap, true);
        }
        for (index, diode) in circuit.diodes.devices.iter().enumerate() {
            // A split sidewall is a junction of the diode it belongs to.
            let owner = diode.split_sidewall_owner().unwrap_or(&diode.name);
            let device = self.device(owner, LedgerKind::Device, false);
            let tap = Tap::Junction {
                pos: diode.node_anode,
                neg: diode.node_cathode,
                index,
            };
            self.part(device, tap, true);
        }
        for (index, mosfet) in circuit.mosfets.devices.iter().enumerate() {
            let device = self.device(&mosfet.name, LedgerKind::Device, false);
            self.part(device, Tap::Mosfet { index }, true);
        }
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            let device = self.device(&bjt.name, LedgerKind::Device, false);
            self.part(device, Tap::Bjt { index }, true);
        }
        for (index, jfet) in circuit.jfets.iter().enumerate() {
            let device = self.device(&jfet.name, LedgerKind::Device, false);
            self.part(device, Tap::Jfet { index }, true);
        }
        let switches = circuit
            .vswitches
            .iter()
            .map(|switch| (&switch.name, switch.node_pos, switch.node_neg))
            .enumerate()
            .map(|(index, nodes)| {
                (
                    nodes,
                    DerivedTransientBranchCurrentKind::VoltageSwitch,
                    index,
                )
            })
            .chain(
                circuit
                    .iswitches
                    .iter()
                    .map(|switch| (&switch.name, switch.node_pos, switch.node_neg))
                    .enumerate()
                    .map(|(index, nodes)| {
                        (
                            nodes,
                            DerivedTransientBranchCurrentKind::CurrentSwitch,
                            index,
                        )
                    }),
            )
            .chain(
                circuit
                    .generic_switches
                    .iter()
                    .map(|switch| (&switch.name, switch.node_pos, switch.node_neg))
                    .enumerate()
                    .map(|(index, nodes)| {
                        (
                            nodes,
                            DerivedTransientBranchCurrentKind::GenericSwitch,
                            index,
                        )
                    }),
            )
            .collect::<Vec<_>>();
        for ((name, pos, neg), kind, index) in switches {
            let device = self.device(name, LedgerKind::Device, false);
            let tap = Tap::Derived {
                pos,
                neg,
                branch: derived(kind, index),
            };
            self.part(device, tap, true);
        }
        for (index, binding) in circuit.xyce_memristors.iter().enumerate() {
            let device = self.device(&binding.name, LedgerKind::Device, false);
            let tap = Tap::Derived {
                pos: binding.node_pos,
                neg: binding.node_neg,
                branch: derived(DerivedTransientBranchCurrentKind::XyceMemristor, index),
            };
            self.part(device, tap, true);
        }
        // A device's series resistances the builder made are accounted under the device.
        let resistors = &circuit.resistors;
        for index in 0..resistors.names.len() {
            let Some(owner) = &resistors.device_owners[index] else {
                continue;
            };
            let device = self.device(owner, LedgerKind::Device, false);
            let stamp = resistors.stamps[index];
            let tap = Tap::Derived {
                pos: stamp.pp.row,
                neg: stamp.nn.row,
                branch: derived(DerivedTransientBranchCurrentKind::LinearResistor, index),
            };
            self.part(device, tap, false);
        }
        self.ledger.uncovered = circuit
            .device_inventory()
            .into_iter()
            .filter(|(family, _)| !COVERED_FAMILIES.contains(family))
            .map(|(family, count)| (family.to_owned(), count))
            .collect();
    }

    /// Every part's terminal voltages and currents and each device's main current at
    /// `solution`, into `self.terminals` and `self.current`.
    fn measure(
        &mut self,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: TransientSampleSources<'_>,
    ) -> Result<(), SimulationError> {
        self.current.fill(0.0);
        let voltage = |node: NodeId| Engine::solution_node_voltage(solution, node);
        for part in &self.parts {
            let slots = &mut self.terminals[part.first..part.first + part.tap.terminals()];
            let current = match part.tap {
                Tap::Derived { pos, neg, branch } => {
                    let current = Engine::derived_transient_branch_current(
                        circuit,
                        solution,
                        time,
                        Some(sources.diode_history),
                        branch,
                    )?;
                    slots[0] = (voltage(pos) - voltage(neg), current);
                    current
                }
                Tap::Branch { pos, neg, unknown } => {
                    let current = solution.get(unknown).copied().unwrap_or(0.0);
                    slots[0] = (voltage(pos) - voltage(neg), current);
                    current
                }
                Tap::Junction { pos, neg, index } => {
                    let drop = voltage(pos) - voltage(neg);
                    let displacement = sources.diode_history.cqd_prev.get(index).copied();
                    let current = circuit.diodes.devices[index].stamped_conduction_current(drop)
                        + displacement.unwrap_or(0.0);
                    slots[0] = (drop, current);
                    current
                }
                Tap::Mosfet { index } => {
                    let mosfet = &circuit.mosfets.devices[index];
                    let displacement = sources
                        .mosfet_history
                        .accepted_displacement_currents
                        .get(index)
                        .copied()
                        .unwrap_or([0.0; 5]);
                    let currents = mosfet
                        .reported_currents_at(solution, displacement)
                        .map_err(SimulationError::Circuit)?;
                    let nodes = [
                        mosfet.node_drain,
                        mosfet.node_gate,
                        mosfet.node_source,
                        mosfet.node_bulk,
                    ];
                    fill(slots, &voltage, &nodes, &currents);
                    currents[0]
                }
                Tap::Bjt { index } => {
                    let bjt = &circuit.bjts.devices[index];
                    let history = sources.bjt_history;
                    // Before its first step a transistor carries only its operating point's
                    // static currents.
                    let currents = match history.accepted_terminal_currents.get(index) {
                        Some(Some(currents)) => *currents,
                        _ if bjt.mna_promoted() => bjt.mna_terminal_currents_at_solution(solution),
                        _ => bjt.operating_point_terminal_currents(),
                    };
                    let nodes = [
                        bjt.node_collector,
                        bjt.node_base,
                        bjt.node_emitter,
                        bjt.node_substrate,
                    ];
                    fill(&mut slots[..4], &voltage, &nodes, &currents);
                    // The share of the base-collector charge outside the base resistance flows
                    // from the authored base to the collector.
                    slots[4] = match bjt.legacy_external_bc_charge_nodes() {
                        Some([base, collector]) => (
                            voltage(base) - voltage(collector),
                            history
                                .accepted_external_bc_current
                                .get(index)
                                .copied()
                                .unwrap_or(0.0),
                        ),
                        None => (0.0, 0.0),
                    };
                    currents[0]
                }
                Tap::Jfet { index } => {
                    let jfet = &circuit.jfets[index];
                    let history = sources.jfet_history;
                    let column = |column: &[Value]| column.get(index).copied().unwrap_or(0.0);
                    let displacement = [
                        column(&history.accepted_cqgs),
                        column(&history.accepted_cqgd),
                        column(&history.accepted_cqds),
                    ];
                    // Its drain and source currents are read on its series resistances, which
                    // carry the currents into the intrinsic drain and source.
                    let currents = jfet
                        .authored_reported_currents(solution, displacement)
                        .map_err(SimulationError::Circuit)?;
                    let nodes = [jfet.drain, jfet.gate, jfet.source];
                    fill(slots, &voltage, &nodes, &currents[..3]);
                    currents[0]
                }
            };
            if part.main {
                self.current[part.device] += current;
            }
        }
        Ok(())
    }

    fn record(&mut self, time: Value) {
        self.ledger.time.push(time);
        for (device, ((energy, squared), current)) in self
            .ledger
            .energy
            .iter_mut()
            .zip(&mut self.ledger.current_squared)
            .zip(&mut self.ledger.current)
            .enumerate()
        {
            energy.push(self.energy[device]);
            squared.push(self.current_squared[device]);
            current.push(self.current[device]);
        }
    }

    fn point(&self, time: Value) -> Point {
        Point {
            time,
            terminals: self.terminals.clone(),
            current: self.current.clone(),
        }
    }

    /// The run's first point.
    pub(super) fn start(
        &mut self,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: TransientSampleSources<'_>,
    ) -> Result<(), SimulationError> {
        self.measure(time, circuit, solution, sources)?;
        self.record(time);
        self.last = Some(self.point(time));
        Ok(())
    }

    /// An accepted point, reached by a step `method` integrated: each device gains the step's
    /// energy.
    pub(super) fn accept(
        &mut self,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: TransientSampleSources<'_>,
        method: IntegrationMethod,
    ) -> Result<(), SimulationError> {
        self.measure(time, circuit, solution, sources)?;
        let held = method == IntegrationMethod::BackwardEuler;
        if let Some(Point {
            time: from,
            terminals,
            current,
        }) = &mut self.last
        {
            let step = time - *from;
            for part in &self.parts {
                let range = part.first..part.first + part.tap.terminals();
                let energy: Value = terminals[range.clone()]
                    .iter()
                    .zip(&self.terminals[range])
                    .map(|(&(v0, i0), &(v1, i1))| {
                        if held {
                            v1 * i1
                        } else {
                            0.25 * (v0 + v1) * (i0 + i1)
                        }
                    })
                    .sum();
                self.energy[part.device] += energy * step;
            }
            for (device, &i0) in current.iter().enumerate() {
                let i1 = self.current[device];
                self.current_squared[device] += step
                    * if held {
                        i1 * i1
                    } else {
                        (i0 * i0 + i0 * i1 + i1 * i1) / 3.0
                    };
            }
            *from = time;
            terminals.copy_from_slice(&self.terminals);
            current.copy_from_slice(&self.current);
        } else {
            self.last = Some(self.point(time));
        }
        self.record(time);
        Ok(())
    }

    /// The state the next step leaves from, where it differs from the point the run published:
    /// the right limit of an event the published row was the left limit of.
    pub(super) fn leave_from(
        &mut self,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: TransientSampleSources<'_>,
    ) -> Result<(), SimulationError> {
        self.measure(time, circuit, solution, sources)?;
        self.last = Some(self.point(time));
        Ok(())
    }

    /// The ledger, with its report over the steady-state window the run kept, or else over the
    /// last whole period of the deck's clock, or of the node clocking a self-clocked circuit, or
    /// else over the whole run.
    pub(super) fn finish(
        mut self,
        steady: Option<&TransientSteadyState>,
        choice: &EfficiencyOptions,
    ) -> TransientEnergyLedger {
        let mut ledger = std::mem::take(&mut self.ledger);
        let steady_window = steady.and_then(|steady| {
            steady.window.map(|(start, end)| {
                if steady.discarded_startup {
                    ledger.drop_before(start);
                }
                (start, end)
            })
        });
        let (Some(&first), Some(&last)) = (ledger.time.first(), ledger.time.last()) else {
            return ledger;
        };
        // A node's clock is known only by its period. Over a whole period a periodic waveform
        // averages the same wherever the period starts, so the last one ends at the run's end.
        let node_period = steady
            .and_then(|steady| steady.period)
            .filter(|period| period.is_finite() && *period > 0.0 && last - period >= first)
            .map(|period| (last - period, last));
        let (window, kind) = match steady_window {
            Some(window) => (window, EfficiencyWindow::SteadyState),
            None => match self
                .clock
                .and_then(|clock| last_period(clock, first, last))
                .or(node_period)
            {
                Some(window) => (window, EfficiencyWindow::LastPeriod),
                None => ((first, last), EfficiencyWindow::WholeRun),
            },
        };
        ledger.report = ledger.report(window, kind, choice).ok();
        ledger
    }
}

/// `slots` from `nodes`' voltages and the `currents` flowing into them.
fn fill(
    slots: &mut [(Value, Value)],
    voltage: &impl Fn(NodeId) -> Value,
    nodes: &[NodeId],
    currents: &[Value],
) {
    for ((slot, &node), &current) in slots.iter_mut().zip(nodes).zip(currents) {
        *slot = (voltage(node), current);
    }
}

/// The last whole period of `clock` between `first` and `last`.
fn last_period(clock: Clock, first: Value, last: Value) -> Option<(Value, Value)> {
    let Clock { period, origin } = clock;
    if !(period.is_finite() && period > 0.0) {
        return None;
    }
    // An edge a hair past the last point, as a stop time on an edge leaves it, is that edge.
    let cycles = ((last - origin) / period + 1e-6).floor();
    let end = (origin + cycles * period).min(last);
    let start = end - period;
    (cycles >= 1.0 && start >= first - 1e-6 * period).then_some((start.max(first), end))
}
