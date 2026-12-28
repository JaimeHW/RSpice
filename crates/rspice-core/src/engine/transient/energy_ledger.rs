//! The energy ledger a transient keeps when its deck asks for an efficiency report: each
//! device's energy over the run, from the voltages and currents at its terminals at every
//! accepted point.
//!
//! A device's terminal currents are the ones Kirchhoff's current law sums at the accepted
//! solution, read as the run's own current outputs read them: a solved branch unknown, or the
//! current the device's companion carries at that point. A compact model's are read off its own
//! stamps: its static stamp evaluated at the accepted solution, plus its charge companion stamped
//! there with the charge currents the step integrated, each of which carries, at the point it was
//! linearized at, the current the device draws there. Its power is the sum over its terminals,
//! internal nodes included, of each one's voltage times the current into it. A device's
//! builder-made series resistances are accounted under the device, and a state that is not an
//! electrical node carries no power.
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
//!
//! [`power_balance`] reads the same terminals once, at an operating point, where no charge moves.

use std::collections::{HashMap, HashSet};

use super::steady_state::{common_period, source_clock_cycles, source_clock_origin};
use super::*;
use crate::NodeId;
use crate::analysis::transient::TransientSteadyState;
use crate::analysis::transient::energy::{
    EfficiencyWindow, LedgerDevice, LedgerKind, TransientEnergyLedger,
};
use crate::circuit::{RowStamp, StampedFamily, SteadyDrive};
use crate::device::mosfet::b3soi::common::SoiCompanionCurrents;
use crate::netlist::EfficiencyOptions;

/// The device families whose terminal currents the ledger reads, as
/// [`crate::circuit::CircuitData::device_inventory`] names them. A K card has no terminals, and
/// a magnetic core has none of its own: its windings are inductors the ledger reads, so its loss
/// and its stored energy are theirs.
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
    "bsim3",
    "bsim4",
    "b3soidd",
    "b3soifd",
    "b3soipd",
    "vdmos",
    "jfet",
    "memristor",
    "tline",
    "nport",
    "vswitch",
    "iswitch",
    "switch",
    "coupling",
    "core",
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
    /// Currents into the drain, gate, source and any separate gate charge nodes.
    Jfet { index: usize, split_charge: bool },
    /// The transmission line at `index`: each port's voltage and the current into its first
    /// node, which leaves by its second.
    Tline { index: usize },
    /// The compact model `index` names among the meter's stamped devices: the currents into
    /// each of its `rows`.
    Stamped { index: usize, rows: usize },
}

impl Tap {
    /// One voltage-current pair per branch or transistor terminal, including
    /// charge branches behind an internal resistance.
    fn terminals(&self) -> usize {
        match self {
            Self::Derived { .. } | Self::Branch { .. } | Self::Junction { .. } => 1,
            Self::Tline { .. } => 2,
            Self::Mosfet { .. } => 4,
            Self::Bjt { .. } => 5,
            Self::Jfet { split_charge, .. } => {
                if *split_charge {
                    5
                } else {
                    3
                }
            }
            Self::Stamped { rows, .. } => *rows,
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

/// A compact model whose currents are read off its own stamps: its family, its index there, and
/// the rows it stamps, its drain first.
#[derive(Debug, Clone)]
struct Stamped {
    family: StampedFamily,
    index: usize,
    rows: Vec<NodeId>,
    /// The states its stamps reach that are not voltages.
    excluded: Vec<NodeId>,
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
    stamped: Vec<Stamped>,
    /// The families a device of stamped a row outside its own: its power is not all read.
    strays: Vec<&'static str>,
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
        let mut meter = Self::empty(reltol);
        let periodic = meter.read_clock(circuit, tstop);
        meter.read_circuit(circuit, &periodic);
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
        meter.size();
        Ok(Some(meter))
    }

    /// A ledger of no device.
    fn empty(reltol: Value) -> Self {
        Self {
            parts: Vec::new(),
            stamped: Vec::new(),
            strays: Vec::new(),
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
        }
    }

    /// Make room for every part's terminals and every device's traces.
    fn size(&mut self) {
        let devices = self.ledger.devices.len();
        let terminals = self
            .parts
            .last()
            .map_or(0, |part| part.first + part.tap.terminals());
        self.terminals = vec![(0.0, 0.0); terminals];
        self.current = vec![0.0; devices];
        self.energy = vec![0.0; devices];
        self.current_squared = vec![0.0; devices];
        self.ledger.energy = vec![Vec::new(); devices];
        self.ledger.current_squared = vec![Vec::new(); devices];
        self.ledger.current = vec![Vec::new(); devices];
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

    /// The clock the circuit's sources share over a run to `tstop`, and the names of the sources
    /// whose waveform repeats, in upper case.
    fn read_clock(
        &mut self,
        circuit: &crate::circuit::CircuitData,
        tstop: Value,
    ) -> HashSet<String> {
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
            common_period(&periods, tstop - origin.max(0.0)).map(|period| Clock {
                period,
                origin: source_clock_origin(origin, period),
            })
        });
        periodic
    }

    /// Every device of `circuit` and the terminals it is read at; `periodic` names the sources
    /// whose waveform repeats.
    fn read_circuit(&mut self, circuit: &crate::circuit::CircuitData, periodic: &HashSet<String>) {
        let electrical = |node: NodeId| !circuit.non_electrical_state_nodes.contains(&node);
        let unknown = |ordinal: usize| circuit.num_nodes() + ordinal - 1;
        let derived = |kind, index| DerivedTransientBranchCurrent { kind, index };
        let repeats = |name: &str| periodic.contains(&name.to_ascii_uppercase());

        let sources = &circuit.voltage_sources;
        for index in 0..sources.names.len() {
            if circuit.is_part_tie(index) {
                continue;
            }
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
            let split_charge = jfet.gate_charge_nodes() != [jfet.source, jfet.drain];
            self.part(
                device,
                Tap::Jfet {
                    index,
                    split_charge,
                },
                true,
            );
        }
        for (index, line) in circuit.tlines.iter().enumerate() {
            // A line of an N-port's rational model carries waves.
            if !electrical(line.node1_pos) {
                continue;
            }
            let device = self.device(&line.name, LedgerKind::Device, false);
            self.part(device, Tap::Tline { index }, true);
        }
        for port in &circuit.nports {
            let device = self.device(&port.name, LedgerKind::Device, false);
            for (k, (&(pos, neg), &branch)) in port.terminals.iter().zip(&port.branches).enumerate()
            {
                let tap = Tap::Branch {
                    pos,
                    neg,
                    unknown: unknown(branch),
                };
                self.part(device, tap, k == 0);
            }
        }
        for family in StampedFamily::ALL {
            for index in 0..circuit.stamped_count(family) {
                let (name, rows, excluded) = circuit.stamped_device(family, index);
                let device = self.device(name, LedgerKind::Device, false);
                let tap = Tap::Stamped {
                    index: self.stamped.len(),
                    rows: rows.len(),
                };
                self.stamped.push(Stamped {
                    family,
                    index,
                    rows,
                    excluded,
                });
                self.part(device, tap, true);
            }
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
    /// `solution`, into `self.terminals` and `self.current`. Without `sources` the solution is an
    /// operating point, where no charge moves and a source holds its DC value.
    fn measure(
        &mut self,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: Option<TransientSampleSources<'_>>,
    ) -> Result<(), SimulationError> {
        self.current.fill(0.0);
        for place in 0..self.parts.len() {
            let current = self.read_part(place, time, circuit, solution, sources)?;
            let part = &self.parts[place];
            if part.main {
                self.current[part.device] += current;
            }
        }
        Ok(())
    }

    /// The terminal voltages and currents of the part at `place` of `self.parts`, into its
    /// `self.terminals`, as [`Self::measure`] reads them, and its main current.
    fn read_part(
        &mut self,
        place: usize,
        time: Value,
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        sources: Option<TransientSampleSources<'_>>,
    ) -> Result<Value, SimulationError> {
        let voltage = |node: NodeId| Engine::solution_node_voltage(solution, node);
        let part = &self.parts[place];
        let slots = &mut self.terminals[part.first..part.first + part.tap.terminals()];
        Ok(match part.tap {
            Tap::Derived { pos, neg, branch } => {
                let current = match sources {
                    Some(sources) => Engine::derived_transient_branch_current(
                        circuit,
                        solution,
                        (time, sources.source_side),
                        Some(sources.diode_history),
                        branch,
                    )?,
                    None => static_branch_current(circuit, solution, branch)?,
                };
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
                let displacement =
                    sources.and_then(|sources| sources.diode_history.cqd_prev.get(index).copied());
                let current = circuit.diodes.devices[index].stamped_conduction_current(drop)
                    + displacement.unwrap_or(0.0);
                slots[0] = (drop, current);
                current
            }
            Tap::Mosfet { index } => {
                let mosfet = &circuit.mosfets.devices[index];
                let displacement = sources
                    .and_then(|sources| {
                        let history = &sources.mosfet_history;
                        history.accepted_displacement_currents.get(index).copied()
                    })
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
                let history = sources.map(|sources| sources.bjt_history);
                // At an operating point, and before its first step, a transistor carries only
                // its static currents.
                let accepted =
                    history.and_then(|history| history.accepted_terminal_currents.get(index));
                let currents = match accepted {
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
                            .and_then(|history| {
                                history.accepted_external_bc_current.get(index).copied()
                            })
                            .unwrap_or(0.0),
                    ),
                    None => (0.0, 0.0),
                };
                currents[0]
            }
            Tap::Jfet {
                index,
                split_charge,
            } => {
                let jfet = &circuit.jfets[index];
                let displacement = sources.map_or([0.0; 3], |sources| {
                    let history = sources.jfet_history;
                    let column = |column: &[Value]| column.get(index).copied().unwrap_or(0.0);
                    [
                        column(&history.accepted_cqgs),
                        column(&history.accepted_cqgd),
                        column(&history.accepted_cqds),
                    ]
                });
                // Its drain and source currents are read on its series resistances, which
                // carry the currents into the intrinsic drain and source.
                let currents = jfet
                    .authored_reported_currents(solution, displacement)
                    .map_err(SimulationError::Circuit)?;
                if split_charge {
                    // Account for each capacitor at its own terminal.
                    // Its series resistor already has a separate tap.
                    let [cs, cd] = jfet.gate_charge_nodes();
                    let [id, ig, is, ..] = currents;
                    let [igs, igd, _] = displacement;
                    let nodes = [jfet.drain, jfet.gate, jfet.source, cs, cd];
                    fill(
                        slots,
                        &voltage,
                        &nodes,
                        &[id + igd, ig, is + igs, -igs, -igd],
                    );
                } else {
                    let nodes = [jfet.drain, jfet.gate, jfet.source];
                    fill(slots, &voltage, &nodes, &currents[..3]);
                }
                currents[0]
            }
            Tap::Tline { index } => {
                let line = &circuit.tlines[index];
                let v1 = voltage(line.node1_pos) - voltage(line.node1_neg);
                let v2 = voltage(line.node2_pos) - voltage(line.node2_neg);
                // A line solved with port branches carries its port currents as unknowns;
                // any other carries the currents its Norton companion gives at the point, and
                // at an operating point is a lossless joint of its two ends.
                let branches = line
                    .txl_branch_ordinals()
                    .or_else(|| line.ltra_branch_ordinals())
                    .or_else(|| line.zero_length_branch_ordinals())
                    .or_else(|| line.rg_branch_ordinals());
                let (i1, i2) = match branches {
                    Some((first, second)) => {
                        let current = |ordinal| {
                            solution
                                .get(circuit.get_branch_matrix_index(ordinal) - 1)
                                .copied()
                                .unwrap_or(0.0)
                        };
                        (current(first), current(second))
                    }
                    None if sources.is_none() => (0.0, 0.0),
                    None => line.transient_port_response(time).port_currents(v1, v2),
                };
                slots[0] = (v1, i1);
                slots[1] = (v2, i2);
                i1
            }
            Tap::Stamped { index, .. } => {
                let Stamped {
                    family,
                    index,
                    rows,
                    excluded,
                } = &self.stamped[index];
                let mut currents = circuit
                    .static_row_currents(*family, *index, solution)
                    .map_err(SimulationError::Circuit)?;
                if let Some(sources) = sources {
                    let mut stamp = RowStamp::new(solution, circuit.num_nodes(), excluded);
                    charge_currents(
                        circuit,
                        *family,
                        *index,
                        solution,
                        sources.charges,
                        &mut stamp,
                    );
                    currents.extend(stamp.currents().map_err(SimulationError::Circuit)?);
                }
                for slot in slots.iter_mut() {
                    *slot = (0.0, 0.0);
                }
                for (row, current) in currents {
                    match rows.iter().position(|&own| own == row) {
                        Some(at) => slots[at].1 += current,
                        None if current != 0.0
                            && !circuit.non_electrical_state_nodes.contains(&row) =>
                        {
                            let name = family.inventory_name();
                            if !self.strays.contains(&name) {
                                self.strays.push(name);
                            }
                        }
                        None => {}
                    }
                }
                for (slot, &row) in slots.iter_mut().zip(rows) {
                    slot.0 = voltage(row);
                }
                slots.first().map_or(0.0, |slot| slot.1)
            }
        })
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
        self.measure(time, circuit, solution, Some(sources))?;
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
        self.measure(time, circuit, solution, Some(sources))?;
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
        self.measure(time, circuit, solution, Some(sources))?;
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
        // A family whose stamp reached a row the ledger does not read is not covered.
        for family in std::mem::take(&mut self.strays) {
            let count = self
                .stamped
                .iter()
                .filter(|device| device.family.inventory_name() == family)
                .count();
            ledger.uncovered.push((family.to_owned(), count));
        }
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

/// The current of `branch` at an operating point: none in a capacitor, the DC value of an
/// independent source.
fn static_branch_current(
    circuit: &mut crate::circuit::CircuitData,
    solution: &[Value],
    branch: DerivedTransientBranchCurrent,
) -> Result<Value, SimulationError> {
    match branch.kind {
        DerivedTransientBranchCurrentKind::LinearCapacitor => Ok(0.0),
        DerivedTransientBranchCurrentKind::IndependentCurrentSource => {
            Ok(circuit.current_sources.dc_values[branch.index])
        }
        _ => Engine::derived_transient_branch_current(
            circuit,
            solution,
            (0.0, SourceTimeSide::Published),
            None,
            branch,
        ),
    }
}

/// The power of every part of `circuit` at the operating point `solution`, from the voltage at
/// each of its terminals and the current into it, as the ledger reads them.
///
/// `report` is the devices' report at the same point: it holds the currents of the Verilog-A
/// instances, which the ledger does not read, and the power of the electronic loads. A source is
/// one by its card, whether it gives power or takes it in; any other part that gives power, as a
/// Verilog-A module can, counts as a source too. A part whose power cannot be worked out is
/// counted as such, and never fails the operating point.
pub(in crate::engine) fn power_balance(
    circuit: &mut crate::circuit::CircuitData,
    solution: &[Value],
    report: &crate::circuit::DeviceOpReport,
) -> crate::PowerBalance {
    let mut meter = EnergyMeter::empty(0.0);
    meter.read_circuit(circuit, &HashSet::new());
    meter.size();

    // A net in other units than volts carries no electrical power.
    let units = circuit.potential_units();
    let electrical = |node: NodeId| units.get(node).is_none_or(Option::is_none);
    let mut powers = vec![Some(0.0); meter.ledger.devices.len()];
    for place in 0..meter.parts.len() {
        if let Tap::Derived { pos, neg, .. } | Tap::Branch { pos, neg, .. } = meter.parts[place].tap
            && (!electrical(pos) || !electrical(neg))
        {
            continue;
        }
        meter.strays.clear();
        let read = meter.read_part(place, 0.0, circuit, solution, None);
        // A stamp that reaches a row that is not the part's own is not all read.
        let read = read.is_ok() && meter.strays.is_empty();
        let part = &meter.parts[place];
        let terminals = &meter.terminals[part.first..part.first + part.tap.terminals()];
        let power: Value = terminals.iter().map(|(volts, amps)| volts * amps).sum();
        let device = &mut powers[part.device];
        *device = device.filter(|_| read).map(|device| device + power);
    }

    let behavioral = &circuit.behavioral_sources;
    let controlled: HashSet<String> = [
        &circuit.vcvs.names,
        &circuit.vccs.names,
        &circuit.cccs.names,
        &circuit.ccvs.names,
    ]
    .into_iter()
    .flatten()
    .chain(behavioral.voltage_sources.iter().map(|source| &source.name))
    .chain(
        // A resistor whose value is an expression runs as a current source.
        behavioral
            .current_sources
            .iter()
            .filter(|source| !source.has_two_terminal_observables())
            .map(|source| &source.name),
    )
    .map(|name| name.to_ascii_uppercase())
    .collect();

    let loads = circuit.electronic_loads.iter();
    let loads: HashSet<&str> = loads.map(|load| &*load.name).collect();
    let mut balance = crate::PowerBalance::default();
    let mut largest: Option<(&str, Value)> = None;
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    let voltage = |node: NodeId| Engine::solution_node_voltage(solution, node);
    {
        let mut count = |name, source: bool, power: Option<Value>| {
            let Some(power) = power.filter(|power| power.is_finite()) else {
                balance.uncounted += 1;
                return;
            };
            if source || power < 0.0 {
                balance.delivered -= power;
            } else {
                balance.dissipated += power;
                if power > largest.map_or(0.0, |(_, most)| most) {
                    largest = Some((name, power));
                }
            }
        };
        for (device, &power) in meter.ledger.devices.iter().zip(&powers) {
            let source = matches!(
                device.kind,
                LedgerKind::VoltageSource | LedgerKind::CurrentSource
            ) || controlled.contains(&device.name.to_ascii_uppercase());
            count(&device.name, source, power);
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices.iter() {
            let power = device
                .external_terminals()
                .iter()
                .zip(device.terminal_currents())
                .zip(&device.nodes)
                .filter(|((terminal, _), _)| terminal.discipline.eq_ignore_ascii_case("electrical"))
                .map(|((_, current), &node)| voltage(node) * current)
                .sum();
            count(&device.instance_name, false, Some(power));
        }
        #[cfg(feature = "veriloga")]
        let modules: HashMap<&str, &crate::circuit::ModuleOpReport> = report
            .entries
            .iter()
            .filter_map(|entry| Some((&*entry.name, entry.module.as_ref()?)))
            .collect();
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices.iter() {
            let power = modules.get(&*device.name).map(|module| {
                device
                    .terminal_names()
                    .iter()
                    .enumerate()
                    .filter_map(|(terminal, port)| {
                        let current = module.quantities.iter().find(|quantity| {
                            quantity.units == "A" && quantity.port.as_deref() == Some(port.as_ref())
                        })?;
                        Some(voltage(device.node_for_terminal(terminal)) * current.value)
                    })
                    .sum()
            });
            count(&device.name, false, power);
        }
        let label = crate::circuit::OpLabel::POWER.as_str();
        for entry in &report.entries {
            if loads.contains(&*entry.name) {
                let power = entry.params.iter().find(|(name, _)| *name == label);
                count(&entry.name, false, power.map(|(_, power)| *power));
            }
        }
    }
    balance.largest = largest.map(|(name, power)| (name.to_owned(), power));

    // A code model without an analog port, a gate or a counter, takes in no power.
    let code_models = circuit
        .xspice_instances
        .iter()
        .filter(|instance| instance.has_analog_stamp_surface())
        .filter(|instance| !loads.contains(&*instance.name))
        .count();
    #[cfg(feature = "veriloga")]
    let mixed_modules = circuit.mixed_signal_hosts.len();
    #[cfg(not(feature = "veriloga"))]
    let mixed_modules = 0;
    balance.uncounted += code_models + circuit.coupled_tlines.len() + mixed_modules;
    balance
}

/// The currents the charges of `family`'s device at `index` carry at the accepted point, into
/// `stamp`: its charge companion stamped at the accepted voltages with the charge currents the
/// step integrated, which is the current the companion carries at the point it was linearized
/// at. Any positive integration gain gives the same currents there.
fn charge_currents(
    circuit: &crate::circuit::CircuitData,
    family: StampedFamily,
    index: usize,
    solution: &[Value],
    charges: ChargeHistories<'_>,
    stamp: &mut RowStamp<'_>,
) {
    let at = |column: &[Value], index: usize| column.get(index).copied().unwrap_or(0.0);
    let soi = |history: &B3SoiTransientHistory, index: usize| SoiCompanionCurrents {
        cqg: at(&history.cqg_prev, index),
        cqb: at(&history.cqb_prev, index),
        cqd: at(&history.cqd_prev, index),
        cqe: at(&history.cqe_prev, index),
        cqth: at(&history.cqth_prev, index),
    };
    match family {
        StampedFamily::Vdmos => {
            let device = &circuit.vdmoses.devices[index];
            let history = charges.vdmos;
            for ((pos, neg), current) in [
                (device.gate_source_charge_nodes(), &history.cqgs_prev),
                (device.gate_drain_charge_nodes(), &history.cqgd_prev),
                (device.gate_bulk_charge_nodes(), &history.cqgb_prev),
                (device.drain_source_charge_nodes(), &history.cqds_prev),
                (device.body_source_charge_nodes(), &history.cqbs_prev),
                (device.body_drain_charge_nodes(), &history.cqbd_prev),
                (device.d1_charge_nodes(), &history.cqd1_prev),
            ] {
                let current = at(current, index);
                stamp.add_current(pos, current);
                stamp.add_current(neg, -current);
            }
        }
        StampedFamily::Bsim3 => {
            let device = &circuit.bsim3v3.devices[index];
            let history = charges.bsim3;
            let (charge, mode) = device.charge_at(solution);
            let (cqg, cqb, cqd) = (
                at(&history.cqg_prev, index),
                at(&history.cqb_prev, index),
                at(&history.cqd_prev, index),
            );
            if device.uses_trnqs() {
                device.stamp_trnqs_charge_companion_with_probe(
                    &charge,
                    mode,
                    1.0,
                    cqg,
                    cqb,
                    cqd,
                    at(&history.cqcheq_prev, index),
                    at(&history.cqcdump_prev, index),
                    solution,
                    stamp,
                    false,
                );
            } else {
                device.stamp_charge_companion(&charge, mode, 1.0, cqg, cqb, cqd, solution, stamp);
            }
        }
        StampedFamily::Bsim4 => {
            let device = &circuit.bsim4v8.devices[index];
            let history = charges.bsim4;
            let (charge, mode) = device.charge_at(solution);
            let (cqg, cqgmid, cqb, cqd, cqbs, cqbd) = (
                at(&history.cqg_prev, index),
                at(&history.cqgmid_prev, index),
                at(&history.cqb_prev, index),
                at(&history.cqd_prev, index),
                at(&history.cqbs_prev, index),
                at(&history.cqbd_prev, index),
            );
            if device.uses_trnqs() {
                device.remove_trnqs_dc_anchor(stamp);
                device.stamp_trnqs_charge_companion_with_probe(
                    &charge,
                    mode,
                    1.0,
                    cqg,
                    cqgmid,
                    cqb,
                    cqd,
                    cqbs,
                    cqbd,
                    at(&history.cqcheq_prev, index),
                    at(&history.cqcdump_prev, index),
                    solution,
                    stamp,
                    false,
                );
            } else {
                device.stamp_charge_companion(
                    &charge, mode, 1.0, cqg, cqgmid, cqb, cqd, cqbs, cqbd, solution, stamp,
                );
            }
        }
        // One history holds the SOI devices, DD then FD then PD.
        StampedFamily::B3soiDd => {
            let device = &circuit.b3soi.devices[index];
            if !device.charges_suppressed() {
                let charge = device.charge_at(solution);
                device.stamp_charge_companion(
                    &charge,
                    1.0,
                    soi(charges.b3soi, index),
                    solution,
                    stamp,
                );
            }
        }
        StampedFamily::B3soiFd => {
            let device = &circuit.b3soi_fd.devices[index];
            if !device.charges_suppressed() {
                let at = circuit.b3soi.devices.len() + index;
                let charge = device.charge_at(solution);
                device.stamp_charge_companion(
                    &charge,
                    1.0,
                    soi(charges.b3soi, at),
                    solution,
                    stamp,
                );
            }
        }
        StampedFamily::B3soiPd => {
            let device = &circuit.b3soi_pd.devices[index];
            if !device.charges_suppressed() {
                let at = circuit.b3soi.devices.len() + circuit.b3soi_fd.devices.len() + index;
                let charge = device.charge_at(solution);
                device.stamp_charge_companion(
                    &charge,
                    1.0,
                    soi(charges.b3soi, at),
                    solution,
                    stamp,
                );
            }
        }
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
    let cycles = (source_clock_cycles(last, origin, period) + 1e-6).floor();
    let end = period.mul_add(cycles, origin).min(last);
    let start = end - period;
    (cycles >= 1.0 && start >= first - 1e-6 * period && start.max(first) < end)
        .then_some((start.max(first), end))
}
