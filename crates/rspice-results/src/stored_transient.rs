//! A transient's rows and events read back from the results-store segment its run wrote, into
//! the engine's own result.
//!
//! A transient run into a result sink returns its result as a shell: everything but the time
//! axis, the saved columns and the event traces, which went to the segment as the run accepted
//! its points. This maps each value slot of the segment's rows to the result column it came
//! from, and moves rows and events back into the shell, so every reader of a stored run (the
//! command line's outputs, the simulation crate's post-processing) reads it the same way.

use std::collections::{HashMap, HashSet};

use rspice_core::analysis::transient::{
    DigitalTrace, RealTrace, TransientDeviceOpTrace, TransientResult, TransientStoreTrace,
};
use rspice_core::engine::{TRANSIENT_SHELL_ANNOTATION, decode_transient_shell};
use rspice_core::execution::{EventPoints, EventProjectionError, EventSource};
use rspice_core::solver::InstanceUnknown;
use rspice_core::xspice::DigitalValue;
use rspice_core::{CurrentImpulseOwner, CurrentImpulseTrace, VoltageImpulseTrace};
use rspice_results_store::{Schema, SegmentIo, SegmentReader, StoreError};

/// A stored transient opened from its segment alone: the result it names, with its events read
/// back and its time and saved columns empty, and the rows to fill them from.
pub struct StoredTransientRun<I: SegmentIo> {
    /// The run's result: every name, unit and event trace, with empty columns.
    pub shell: TransientResult,
    /// The segment's rows.
    pub reader: SegmentReader<I>,
    /// Each value slot's place in [`Self::shell`].
    pub targets: Vec<SlotTarget>,
    /// `(device, parameter)` of each instance-parameter column.
    pub parameters: Vec<(String, String)>,
}

impl<I: SegmentIo> StoredTransientRun<I> {
    /// Open the transient a segment holds, with no engine and no netlist. A run that ended
    /// kept its result's shell with its rows, and the result is the one it returned, trace for
    /// trace; a segment closed without it (a crash, a full disk) is named from its schema alone
    /// ([`transient_shell`]).
    pub fn open(io: I) -> Result<Self, StoreError> {
        Self::open_filling(SegmentReader::open(io)?, fill_events)
    }

    /// [`Self::open`] with the digital and real event histories left in the segment, for a
    /// [`StoreEvents`] to read there or [`fill_event_traces`] to read back.
    pub fn open_leaving_events(io: I) -> Result<Self, StoreError> {
        Self::from_reader_leaving_events(SegmentReader::open(io)?)
    }

    /// Like [`Self::open_leaving_events`], using the same reader a caller
    /// already checked against a manifest or a resource limit.
    pub fn from_reader_leaving_events(reader: SegmentReader<I>) -> Result<Self, StoreError> {
        Self::open_filling(reader, fill_impulses)
    }

    fn open_filling(
        reader: SegmentReader<I>,
        fill: fn(&SegmentReader<I>, &mut TransientResult) -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        let mut shell = match reader.annotation(TRANSIENT_SHELL_ANNOTATION) {
            Some(bytes) => decode_transient_shell(bytes),
            None => transient_shell(reader.schema()),
        }
        .map_err(StoreError::Schema)?;
        let targets = slot_targets(&reader, &shell).map_err(StoreError::Schema)?;
        fill(&reader, &mut shell)?;
        let parameters = instance_parameters(&reader);
        Ok(Self {
            shell,
            reader,
            targets,
            parameters,
        })
    }

    /// Read every row into the result, and each instance parameter as the constant trace the
    /// run kept, so the result is the one the run returned in memory.
    pub fn read_all(&mut self) -> Result<(), StoreError> {
        let rows = usize::try_from(self.reader.rows()).map_err(|_| {
            StoreError::Schema("the segment holds more rows than this host can address".into())
        })?;
        fill_rows(&self.reader, &self.targets, &mut self.shell, 0, rows)?;
        let mut adoption = InstanceParameterAdoption::of(&self.shell);
        for (slot, &target) in self.targets.iter().enumerate() {
            let SlotTarget::Parameter(index) = target else {
                continue;
            };
            let values = self.reader.read_slot(slot, 0, rows)?;
            let (device, parameter) = &self.parameters[index];
            adoption.adopt(&mut self.shell, device, parameter, values);
        }
        Ok(())
    }
}

/// The result a stored transient's schema names, with every column empty: its saved nodes (a
/// Verilog-A instance's unknowns marked as the run marked them, each node's discipline unit
/// kept), branches, step sizes, store traces, device values, event traces and impulse traces.
/// Instance parameters are adopted when their rows are read.
///
/// A node or branch the run did not save is not named. An impulse trace is complete, as the
/// engine records every impulse of a trace it keeps.
pub fn transient_shell(schema: &Schema) -> Result<TransientResult, String> {
    let mut shell = TransientResult {
        time: Vec::new(),
        step_sizes: Vec::new(),
        voltages: Vec::new(),
        branch_currents: Vec::new(),
        num_nodes: 0,
        node_names: Vec::new(),
        branch_names: Vec::new(),
        instance_unknowns: Vec::new(),
        potential_units: Vec::new(),
        event_only_nodes: Vec::new(),
        current_impulses: None,
        voltage_impulses: None,
        digital_traces: Vec::new(),
        digital_buses: Vec::new(),
        real_traces: Vec::new(),
        hdl_sources: Vec::new(),
        unsaved_device_ops: Vec::new(),
        device_op_traces: Vec::new(),
        store_traces: Vec::new(),
        steady_state: None,
        energy: None,
        wave_files: Vec::new(),
        fft_results: Vec::new(),
    };
    for signal in &schema.signals {
        let name = signal.name.clone();
        match signal.quantity.as_str() {
            "voltage" | "instance_current" | "instance_private" => {
                let (unknown, unit) = match signal.quantity.as_str() {
                    "instance_current" => (Some(InstanceUnknown::BranchCurrent), None),
                    "instance_private" => (Some(InstanceUnknown::Private), None),
                    _ => (None, (signal.unit != "V").then(|| signal.unit.clone())),
                };
                shell.node_names.push(name);
                shell.voltages.push(Vec::new());
                shell.instance_unknowns.push(unknown);
                shell.potential_units.push(unit);
                shell.event_only_nodes.push(None);
            }
            "current" => {
                shell.branch_names.push(name);
                shell.branch_currents.push(Vec::new());
            }
            "store" => shell.store_traces.push(TransientStoreTrace {
                name,
                values: Vec::new(),
            }),
            "device_op" => shell.device_op_traces.push(TransientDeviceOpTrace {
                device_name: signal.path.clone(),
                parameter: name,
                values: Vec::new(),
            }),
            "digital" => shell.digital_traces.push(DigitalTrace {
                node_name: name,
                points: Vec::new(),
                hdl_time_precision: None,
            }),
            "real_event" => shell.real_traces.push(RealTrace {
                node_name: name,
                points: Vec::new(),
            }),
            "current_impulse" => {
                let owner = if signal.path.is_empty() {
                    CurrentImpulseOwner::Branch { branch_name: name }
                } else {
                    CurrentImpulseOwner::DeviceLead {
                        device_name: signal.path.clone(),
                        parameter: name,
                    }
                };
                shell
                    .current_impulses
                    .get_or_insert_default()
                    .push(CurrentImpulseTrace {
                        owner,
                        complete: true,
                        points: Vec::new(),
                        derivatives: Vec::new(),
                    });
            }
            "voltage_impulse" => {
                shell
                    .voltage_impulses
                    .get_or_insert_default()
                    .push(VoltageImpulseTrace {
                        node_name: name,
                        complete: true,
                        points: Vec::new(),
                        derivatives: Vec::new(),
                    })
            }
            // A trace's derivatives are read with its impulses; step sizes and instance
            // parameters are rows.
            "current_impulse_derivative"
            | "voltage_impulse_derivative"
            | "step_size"
            | "instance_parameter" => {}
            other => {
                return Err(format!(
                    "the transient store holds a '{other}' signal '{}' a transient result has no \
                     place for",
                    signal.name
                ));
            }
        }
    }
    shell.num_nodes = shell.node_names.len();
    Ok(shell)
}

/// Where one value slot of a row belongs in the in-memory result.
#[derive(Debug, Clone, Copy)]
pub enum SlotTarget {
    /// A node's voltage: its index in the result's nodes.
    Voltage(usize),
    /// A branch's current: its index in the result's branches.
    Current(usize),
    /// An instance parameter the run kept as a constant column: its index in
    /// [`instance_parameters`].
    Parameter(usize),
    /// The step that reached each point.
    StepSize,
    /// A store trace (a memristor's resistance): its index in the result's store traces.
    Store(usize),
    /// A device operating-point value: its index in the result's device traces.
    DeviceOp(usize),
}

impl SlotTarget {
    /// The result column this slot's values fill; an instance parameter's is adopted whole.
    pub fn column(self, result: &mut TransientResult) -> Option<&mut Vec<f64>> {
        match self {
            SlotTarget::Voltage(node) => result.voltages.get_mut(node),
            SlotTarget::Current(branch) => result.branch_currents.get_mut(branch),
            SlotTarget::StepSize => Some(&mut result.step_sizes),
            SlotTarget::Store(index) => result
                .store_traces
                .get_mut(index)
                .map(|trace| &mut trace.values),
            SlotTarget::DeviceOp(index) => result
                .device_op_traces
                .get_mut(index)
                .map(|trace| &mut trace.values),
            SlotTarget::Parameter(_) => None,
        }
    }
}

/// Read the run's event signals back into the traces the result names: its digital and real
/// event traces and its impulse traces, each of which the run moved to the store as it went.
pub fn fill_events<I: SegmentIo>(
    reader: &SegmentReader<I>,
    shell: &mut TransientResult,
) -> Result<(), StoreError> {
    fill_events_of(reader, shell, |_| true)
}

/// [`fill_events`] of the impulse traces alone. The digital and real event traces stay in the
/// store, for [`StoreEvents`] to read or [`fill_event_traces`] to read back.
pub fn fill_impulses<I: SegmentIo>(
    reader: &SegmentReader<I>,
    shell: &mut TransientResult,
) -> Result<(), StoreError> {
    fill_events_of(reader, shell, |quantity| !is_event_trace(quantity))
}

/// [`fill_events`] of the digital and real event traces alone.
pub fn fill_event_traces<I: SegmentIo>(
    reader: &SegmentReader<I>,
    shell: &mut TransientResult,
) -> Result<(), StoreError> {
    fill_events_of(reader, shell, is_event_trace)
}

/// Whether a store signal of `quantity` is a digital or real event trace.
fn is_event_trace(quantity: &str) -> bool {
    matches!(quantity, "digital" | "real_event")
}

/// [`fill_events`] of the event signals whose quantity `read` takes.
fn fill_events_of<I: SegmentIo>(
    reader: &SegmentReader<I>,
    shell: &mut TransientResult,
    read: impl Fn(&str) -> bool,
) -> Result<(), StoreError> {
    use rspice_core::analysis::transient::{DigitalTracePoint, RealTracePoint};
    use rspice_core::{
        CurrentImpulseOwner, CurrentImpulsePoint, ImpulseDerivative, VoltageImpulsePoint,
    };
    use rspice_results_store::EventValue;
    let events: Vec<(usize, String, String, String)> = reader
        .schema()
        .signals
        .iter()
        .enumerate()
        .filter(|(_, signal)| signal.kind.slots() == 0 && read(&signal.quantity))
        .map(|(id, signal)| {
            (
                id,
                signal.quantity.clone(),
                signal.name.clone(),
                signal.path.clone(),
            )
        })
        .collect();
    let malformed = |what: &str, name: &str| StoreError::Io {
        kind: std::io::ErrorKind::InvalidData,
        message: format!("the transient store's {what} signal '{name}' holds a change it cannot"),
    };
    for (id, quantity, name, path) in events {
        let changes = reader.events(id, f64::NEG_INFINITY, f64::INFINITY)?;
        let real = |value: &EventValue| match value {
            EventValue::Real(value) => Some(*value),
            _ => None,
        };
        let current = |owner: &CurrentImpulseOwner| match owner {
            CurrentImpulseOwner::Branch { branch_name } => path.is_empty() && *branch_name == name,
            CurrentImpulseOwner::DeviceLead {
                device_name,
                parameter,
            } => *device_name == path && *parameter == name,
        };
        match quantity.as_str() {
            "digital" => {
                let Some(trace) = shell
                    .digital_traces
                    .iter_mut()
                    .find(|t| t.node_name == name)
                else {
                    continue;
                };
                trace.points = changes
                    .iter()
                    .map(|change| {
                        DigitalValue::from_store_strength(change.strength)
                            .map(|value| DigitalTracePoint {
                                time: change.time,
                                value,
                            })
                            .ok_or_else(|| malformed("digital", &name))
                    })
                    .collect::<Result<_, _>>()?;
            }
            "real_event" => {
                let Some(trace) = shell.real_traces.iter_mut().find(|t| t.node_name == name) else {
                    continue;
                };
                trace.points = changes
                    .iter()
                    .map(|change| {
                        real(&change.value)
                            .map(|value| RealTracePoint {
                                time: change.time,
                                value,
                            })
                            .ok_or_else(|| malformed("real event", &name))
                    })
                    .collect::<Result<_, _>>()?;
            }
            "current_impulse" | "current_impulse_derivative" => {
                let Some(trace) = shell
                    .current_impulses
                    .iter_mut()
                    .flatten()
                    .find(|trace| current(&trace.owner))
                else {
                    continue;
                };
                if quantity == "current_impulse" {
                    trace.points = changes
                        .iter()
                        .map(|change| {
                            real(&change.value)
                                .map(|charge_coulombs| CurrentImpulsePoint {
                                    time: change.time,
                                    charge_coulombs,
                                })
                                .ok_or_else(|| malformed("impulse", &name))
                        })
                        .collect::<Result<_, _>>()?;
                } else {
                    trace.derivatives =
                        derivatives(&changes).ok_or_else(|| malformed("impulse", &name))?;
                }
            }
            "voltage_impulse" | "voltage_impulse_derivative" => {
                let Some(trace) = shell
                    .voltage_impulses
                    .iter_mut()
                    .flatten()
                    .find(|trace| trace.node_name == name)
                else {
                    continue;
                };
                if quantity == "voltage_impulse" {
                    trace.points = changes
                        .iter()
                        .map(|change| {
                            real(&change.value)
                                .map(|volt_seconds| VoltageImpulsePoint {
                                    time: change.time,
                                    volt_seconds,
                                })
                                .ok_or_else(|| malformed("impulse", &name))
                        })
                        .collect::<Result<_, _>>()?;
                } else {
                    trace.derivatives =
                        derivatives(&changes).ok_or_else(|| malformed("impulse", &name))?;
                }
            }
            _ => {}
        }
    }
    /// An impulse derivative's order is its change's sequence.
    fn derivatives(
        changes: &[rspice_results_store::EventChange],
    ) -> Option<Vec<ImpulseDerivative>> {
        changes
            .iter()
            .map(|change| match change.value {
                EventValue::Real(coefficient) => Some(ImpulseDerivative {
                    time: change.time,
                    order: change.sequence,
                    coefficient,
                }),
                _ => None,
            })
            .collect()
    }
    Ok(())
}

/// A stored transient's digital and real event histories, read from its segment one `EVENTS`
/// frame at a time rather than held: the [`EventSource`] of the traces a shell names, each with
/// the points [`fill_event_traces`] would read into it.
pub struct StoreEvents<I: SegmentIo> {
    reader: SegmentReader<I>,
    /// Per digital trace of the shell, its store signal, if the store has one, and its node.
    digital: Vec<(Option<usize>, String)>,
    /// Per real event trace of the shell, likewise.
    real: Vec<(Option<usize>, String)>,
}

impl<I: SegmentIo> StoreEvents<I> {
    /// The histories of `shell`'s event traces in the segment `reader` reads.
    pub fn new(reader: SegmentReader<I>, shell: &TransientResult) -> Self {
        let mut digital: Vec<(Option<usize>, String)> = shell
            .digital_traces
            .iter()
            .map(|trace| (None, trace.node_name.clone()))
            .collect();
        let mut real: Vec<(Option<usize>, String)> = shell
            .real_traces
            .iter()
            .map(|trace| (None, trace.node_name.clone()))
            .collect();
        // As [`fill_event_traces`] reads them: each signal fills the first trace of its name,
        // and a later signal of the same name replaces what an earlier one filled.
        for (id, signal) in reader.schema().signals.iter().enumerate() {
            if signal.kind.slots() != 0 {
                continue;
            }
            let traces = match signal.quantity.as_str() {
                "digital" => &mut digital,
                "real_event" => &mut real,
                _ => continue,
            };
            if let Some(trace) = traces.iter_mut().find(|(_, node)| *node == signal.name) {
                trace.0 = Some(id);
            }
        }
        Self {
            reader,
            digital,
            real,
        }
    }

    /// The changes of store signal `signal` in commit order, a frame at a time.
    fn changes(
        &self,
        signal: Option<usize>,
    ) -> impl Iterator<Item = Result<rspice_results_store::EventChange, StoreError>> + '_ {
        let (signal, mut frames, mut failed) =
            match signal.map(|signal| (signal, self.reader.event_frames(signal))) {
                Some((signal, Ok(frames))) => (signal, frames, None),
                Some((signal, Err(error))) => (signal, 0, Some(error)),
                None => (0, 0, None),
            };
        let mut next = 0;
        // The open frame, last change first.
        let mut open: Vec<rspice_results_store::EventChange> = Vec::new();
        std::iter::from_fn(move || {
            loop {
                if let Some(error) = failed.take() {
                    return Some(Err(error));
                }
                if let Some(change) = open.pop() {
                    return Some(Ok(change));
                }
                if next >= frames {
                    return None;
                }
                if let Err(error) = self.reader.read_event_frame(signal, next, &mut open) {
                    frames = 0;
                    return Some(Err(error));
                }
                open.reverse();
                next += 1;
            }
        })
    }

    fn count(&self, signal: Option<usize>) -> usize {
        signal
            .and_then(|signal| self.reader.event_count(signal).ok())
            .map_or(0, |count| usize::try_from(count).unwrap_or(usize::MAX))
    }
}

impl<I: SegmentIo> EventSource for StoreEvents<I> {
    fn digital(&self, index: usize) -> EventPoints<'_, DigitalValue> {
        let (signal, node) = self
            .digital
            .get(index)
            .map_or((None, ""), |(signal, node)| (*signal, node.as_str()));
        Box::new(self.changes(signal).map(move |change| {
            let change = change.map_err(|error| unreadable(node, &error.to_string()))?;
            DigitalValue::from_store_strength(change.strength)
                .map(|value| (change.time, value))
                .ok_or_else(|| unreadable(node, "the store holds a digital change it cannot"))
        }))
    }

    fn real(&self, index: usize) -> EventPoints<'_, f64> {
        let (signal, node) = self
            .real
            .get(index)
            .map_or((None, ""), |(signal, node)| (*signal, node.as_str()));
        Box::new(self.changes(signal).map(move |change| {
            let change = change.map_err(|error| unreadable(node, &error.to_string()))?;
            match change.value {
                rspice_results_store::EventValue::Real(value) => Ok((change.time, value)),
                _ => Err(unreadable(
                    node,
                    "the store holds a real event change it cannot",
                )),
            }
        }))
    }

    fn digital_count(&self, index: usize) -> usize {
        self.count(self.digital.get(index).and_then(|trace| trace.0))
    }

    fn real_count(&self, index: usize) -> usize {
        self.count(self.real.get(index).and_then(|trace| trace.0))
    }
}

fn unreadable(node: &str, reason: &str) -> EventProjectionError {
    EventProjectionError::Source {
        node: node.to_owned(),
        reason: reason.to_owned(),
    }
}

/// Each slot's place in the result: the store's voltages are the saved nodes in node order, then
/// its currents the saved branches in branch order, so each name is the next one of its kind.
pub fn slot_targets<I: SegmentIo>(
    reader: &SegmentReader<I>,
    shell: &TransientResult,
) -> Result<Vec<SlotTarget>, String> {
    let (mut next_node, mut next_branch, mut parameters) = (0usize, 0usize, 0usize);
    let mut targets = Vec::with_capacity(reader.slots());
    // A device value and a store trace are found by name, once each: indexed here, so a run with
    // a device value of each of a million devices finds them all in one pass, not one search of
    // every trace per value. The first trace of a name is the one a search would find.
    let mut device_traces = HashMap::with_capacity(shell.device_op_traces.len());
    for (index, trace) in shell.device_op_traces.iter().enumerate() {
        device_traces
            .entry((trace.device_name.as_str(), trace.parameter.as_str()))
            .or_insert(index);
    }
    let mut store_traces = HashMap::with_capacity(shell.store_traces.len());
    for (index, trace) in shell.store_traces.iter().enumerate() {
        store_traces.entry(trace.name.as_str()).or_insert(index);
    }
    for signal in &reader.schema().signals {
        // An event signal takes no slot; its changes are read on their own.
        if signal.kind.slots() == 0 {
            continue;
        }
        if signal.quantity == "instance_parameter" {
            targets.push(SlotTarget::Parameter(parameters));
            parameters += 1;
            continue;
        }
        if signal.quantity == "step_size" {
            targets.push(SlotTarget::StepSize);
            continue;
        }
        if signal.quantity == "device_op" {
            let index = device_traces
                .get(&(signal.path.as_str(), signal.name.as_str()))
                .copied()
                .ok_or_else(|| {
                    format!(
                        "the transient store's device value '{}' of '{}' is not a result device \
                         trace",
                        signal.name, signal.path
                    )
                })?;
            targets.push(SlotTarget::DeviceOp(index));
            continue;
        }
        if signal.quantity == "store" {
            let index = store_traces
                .get(signal.name.as_str())
                .copied()
                .ok_or_else(|| {
                    format!(
                        "the transient store's trace '{}' is not a result store trace",
                        signal.name
                    )
                })?;
            targets.push(SlotTarget::Store(index));
            continue;
        }
        let (names, next, voltage) = match signal.quantity.as_str() {
            "voltage" | "instance_current" | "instance_private" => {
                (&shell.node_names, &mut next_node, true)
            }
            "current" => (&shell.branch_names, &mut next_branch, false),
            other => {
                return Err(format!(
                    "the transient store holds a '{other}' signal '{}' the result has no column for",
                    signal.name
                ));
            }
        };
        let found = names[(*next).min(names.len())..]
            .iter()
            .position(|name| *name == signal.name)
            .map(|offset| *next + offset)
            .ok_or_else(|| {
                format!(
                    "the transient store's signal '{}' is not a result column",
                    signal.name
                )
            })?;
        *next = found + 1;
        targets.push(if voltage {
            SlotTarget::Voltage(found)
        } else {
            SlotTarget::Current(found)
        });
    }
    Ok(targets)
}

/// The device traces a result holds, by name, for taking back the instance parameters a store
/// kept as columns: each is adopted as [`TransientResult::adopt_instance_parameter`] adopts one,
/// unless the device already reported it, without a search of every trace per parameter. A run
/// of a million devices takes back a million of them.
pub struct InstanceParameterAdoption {
    held: HashSet<(String, String)>,
}

impl InstanceParameterAdoption {
    /// The traces `shell` holds now.
    pub fn of(shell: &TransientResult) -> Self {
        Self {
            held: shell
                .device_op_traces
                .iter()
                .map(|trace| {
                    (
                        trace.device_name.to_ascii_lowercase(),
                        trace.parameter.to_ascii_lowercase(),
                    )
                })
                .collect(),
        }
    }

    /// Adopt `parameter` of `device` into `shell` as the constant trace `values`, unless a trace
    /// of that name, in any case, is there already.
    pub fn adopt(
        &mut self,
        shell: &mut TransientResult,
        device: &str,
        parameter: &str,
        values: Vec<f64>,
    ) {
        if self
            .held
            .insert((device.to_ascii_lowercase(), parameter.to_ascii_lowercase()))
        {
            shell.device_op_traces.push(TransientDeviceOpTrace {
                device_name: device.to_owned(),
                parameter: parameter.to_owned(),
                values,
            });
        }
    }
}

/// `(device, parameter)` of each instance-parameter column, in slot order: what
/// [`SlotTarget::Parameter`] indexes.
pub fn instance_parameters<I: SegmentIo>(reader: &SegmentReader<I>) -> Vec<(String, String)> {
    reader
        .schema()
        .signals
        .iter()
        .filter(|signal| signal.quantity == "instance_parameter")
        .map(|signal| (signal.path.clone(), signal.name.clone()))
        .collect()
}

/// Move rows `first .. first + count` into `result`'s time and saved columns.
pub fn fill_rows<I: SegmentIo>(
    reader: &SegmentReader<I>,
    targets: &[SlotTarget],
    result: &mut TransientResult,
    first: u64,
    count: usize,
) -> Result<(), StoreError> {
    result.time = reader.read_x(first, count)?;
    for (slot, &target) in targets.iter().enumerate() {
        let Some(column) = target.column(result) else {
            continue;
        };
        *column = reader.read_slot(slot, first, count)?;
    }
    Ok(())
}

/// Move the first and last rows into `result`'s time and saved columns: what a statement that
/// reads only event operands reads of the run, and the row a PARAM reads.
pub fn fill_span<I: SegmentIo>(
    reader: &SegmentReader<I>,
    targets: &[SlotTarget],
    result: &mut TransientResult,
) -> Result<(), StoreError> {
    fill_span_unless_stopped(reader, targets, result, &|| false).map(|_| ())
}

/// [`fill_span`], asking `stopped` before each column, since a run of a million devices takes
/// seconds to read even this much: false, with the columns read so far, once it says the reader
/// stopped.
pub fn fill_span_unless_stopped<I: SegmentIo>(
    reader: &SegmentReader<I>,
    targets: &[SlotTarget],
    result: &mut TransientResult,
    stopped: &dyn Fn() -> bool,
) -> Result<bool, StoreError> {
    let rows = reader.rows();
    let ends: &[u64] = if rows > 1 { &[0, rows - 1] } else { &[0] };
    result.time.clear();
    for &row in ends {
        result.time.extend(reader.read_x(row, 1)?);
    }
    for (slot, &target) in targets.iter().enumerate() {
        if stopped() {
            return Ok(false);
        }
        let Some(column) = target.column(result) else {
            continue;
        };
        column.clear();
        for &row in ends {
            column.extend(reader.read_slot(slot, row, 1)?);
        }
    }
    Ok(true)
}

/// Empty `result`'s time and saved columns again, giving their memory back.
pub fn clear_rows(targets: &[SlotTarget], result: &mut TransientResult) {
    result.time = Vec::new();
    for &target in targets {
        if let Some(column) = target.column(result) {
            *column = Vec::new();
        }
    }
}

/// The first non-finite saved value in result order, as the in-memory check finds it: the first
/// slot that has one, at its first such row, as `(slot, row, value)`. Step sizes, store traces
/// and device values are not checked, as the in-memory check reads the saved waveforms and
/// parameters only.
pub fn first_non_finite<I: SegmentIo>(
    reader: &SegmentReader<I>,
    targets: &[SlotTarget],
) -> Result<Option<(usize, u64, f64)>, StoreError> {
    NonFinite::of_chunks(reader, targets, 0..reader.chunk_spans().len()).verdict()
}

/// What the search of [`first_non_finite`] finds in some of a segment's chunks. Chunks can be
/// searched apart, on several threads: [`Self::then`] joins what was found into what one search
/// of them all finds.
pub struct NonFinite(Vec<Option<Found>>);

/// What a slot's search ended at.
enum Found {
    Value { row: u64, value: f64 },
    Unreadable { chunk: usize, error: StoreError },
}

impl NonFinite {
    /// Search `chunks`, each slot to its first value that is not finite.
    pub fn of_chunks<I: SegmentIo>(
        reader: &SegmentReader<I>,
        targets: &[SlotTarget],
        chunks: std::ops::Range<usize>,
    ) -> Self {
        let mut first: Vec<Option<Found>> = targets.iter().map(|_| None).collect();
        let spans = reader.chunk_spans().map(|(start, _)| start);
        let mut values = Vec::new();
        for (chunk, start) in spans.enumerate().take(chunks.end).skip(chunks.start) {
            for (slot, found) in first.iter_mut().enumerate() {
                if found.is_some()
                    || matches!(
                        targets[slot],
                        SlotTarget::StepSize | SlotTarget::Store(_) | SlotTarget::DeviceOp(_)
                    )
                {
                    continue;
                }
                *found = match reader.read_chunk_slot(chunk, slot, &mut values) {
                    Err(error) => Some(Found::Unreadable { chunk, error }),
                    Ok(()) => (values.iter().position(|value| !value.is_finite())).map(|at| {
                        Found::Value {
                            row: start + at as u64,
                            value: values[at],
                        }
                    }),
                };
            }
        }
        Self(first)
    }

    /// This search carried on through the chunks `later` searched.
    pub fn then(self, later: Self) -> Self {
        let slots = self.0.into_iter().zip(later.0);
        Self(slots.map(|(first, later)| first.or(later)).collect())
    }

    /// What [`first_non_finite`] answers: an error where a chunk could not be read before its
    /// slot's search had ended.
    pub fn verdict(self) -> Result<Option<(usize, u64, f64)>, StoreError> {
        let (mut first, mut unreadable) = (None, None);
        for (slot, found) in self.0.into_iter().enumerate() {
            match found {
                Some(Found::Value { row, value }) => {
                    first.get_or_insert((slot, row, value));
                }
                Some(Found::Unreadable { chunk, error })
                    if unreadable.as_ref().is_none_or(|(at, _)| chunk < *at) =>
                {
                    unreadable = Some((chunk, error));
                }
                _ => {}
            }
        }
        match unreadable {
            Some((_, error)) => Err(error),
            None => Ok(first),
        }
    }
}

/// The name a slot's values carry in `shell`, as a refusal names it.
pub fn slot_name<'a>(
    target: SlotTarget,
    shell: &'a TransientResult,
    parameters: &'a [(String, String)],
) -> &'a str {
    match target {
        SlotTarget::Voltage(node) => shell.node_names.get(node).map_or("node", String::as_str),
        SlotTarget::Current(branch) => shell
            .branch_names
            .get(branch)
            .map_or("branch", String::as_str),
        SlotTarget::Parameter(index) => parameters
            .get(index)
            .map_or("parameter", |(_, parameter)| parameter.as_str()),
        SlotTarget::StepSize => "step",
        SlotTarget::Store(index) => shell
            .store_traces
            .get(index)
            .map_or("store", |trace| trace.name.as_str()),
        SlotTarget::DeviceOp(index) => shell
            .device_op_traces
            .get(index)
            .map_or("device", |trace| trace.parameter.as_str()),
    }
}

#[cfg(test)]
mod tests;
