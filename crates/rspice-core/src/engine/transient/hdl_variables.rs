//! The HDL nets and variables a run's `.ESAVE` names (`.esave xtb.pass
//! xtb.mv`), published as ordinary digital and real traces under their
//! instance paths.
//!
//! A real or a scalar takes one trace slot and a vector one per bit. A
//! vector's bits trace as `name[k]`, most significant first, under a bus the
//! engine declares as `name`, the way a VCD reader names a vector's bits. The
//! HDL host publishes a variable's value at the end of each time step it
//! changed in, through the observer its value change dump uses, and adds
//! every variable's value at each accepted point; both arrive here by slot
//! and are recorded as changes, like an event node's.
//!
//! At the end of the run, every traced HDL signal, these variables and the
//! HDL ports the event nets are, is given its declaration and drivers.

#[cfg(feature = "veriloga")]
use crate::SimulationError;
use crate::Value;
use crate::analysis::transient::{DigitalBusDeclaration, TransientResult};
use crate::xspice::event_trace::{EventTracePoint, settle_trace_points};
use std::collections::BTreeMap;

/// VCD, result stores and streamed JSON use finite reals. A companion
/// logic trace says when the last numeric observation is valid.
#[derive(Debug)]
struct RealState {
    name: String,
    trace: Option<usize>,
}

impl RealState {
    fn record(&mut self, result: &mut TransientResult, time: Value, value: Value) -> usize {
        use crate::xspice::{DigitalState, DigitalStrength, DigitalValue, EventValue};
        use rspice_veriloga_runtime::real_net::{RealNetValue, RealSlot};
        let state = match RealSlot::from_abi(value).decode() {
            RealNetValue::Number(_) => DigitalValue::one(),
            RealNetValue::Unknown => DigitalValue::unknown(),
            RealNetValue::HighImpedance => {
                DigitalValue::new(DigitalState::HighZ, DigitalStrength::Strong)
            }
        };
        result.record_named_event_value(
            time,
            &self.name,
            EventValue::Digital(state),
            &mut self.trace,
        )
    }
}

/// A run's traced HDL variables and the traces they publish to.
#[derive(Debug, Default)]
pub(super) struct HdlVariableCapture {
    /// The variables, each with its host's place and the name it is traced
    /// under, for the run's source map.
    #[cfg(feature = "veriloga")]
    variables: Vec<(usize, String, crate::xspice::verilog::HdlVariable)>,
    /// Per slot: its trace's name.
    slots: Vec<String>,
    /// Per slot: its trace's index in the result, from its first value.
    traces: Vec<Option<usize>>,
    /// The publications of one accepted point, kept for their capacity.
    points: Vec<EventTracePoint>,
    /// One bus over the bits of each vector variable.
    buses: Vec<DigitalBusDeclaration>,
    net_states: BTreeMap<usize, RealState>,
    slot_states: BTreeMap<usize, RealState>,
}

impl HdlVariableCapture {
    /// Lay out the slots of these variables, each with the name it is
    /// traced under, and have the circuit publish them.
    #[cfg(feature = "veriloga")]
    pub(super) fn configure(
        circuit: &mut crate::circuit::CircuitData,
        variables: &[(usize, String, crate::xspice::verilog::HdlVariable)],
        nodes: &[String],
        retained: &[bool],
    ) -> Result<Self, SimulationError> {
        use rspice_veriloga::canonical_ir::digital::DigitalRealResolution;
        let mut capture = Self::default();
        let mut used_names = None;
        let mut state = |name: &str| {
            let used = used_names.get_or_insert_with(|| {
                nodes
                    .iter()
                    .map(String::as_str)
                    .chain(variables.iter().map(|(_, name, _)| name.as_str()))
                    .collect::<std::collections::HashSet<_>>()
            });
            let name =
                crate::analysis::transient::real_state_trace_name(name, |n| used.contains(n));
            RealState { name, trace: None }
        };
        for host in &circuit.mixed_signal_hosts {
            for node in host.four_state_real_nodes() {
                if let Some(index) = node.checked_sub(1)
                    && retained.get(index) == Some(&true)
                    && let Some(name) = nodes.get(index)
                {
                    capture
                        .net_states
                        .entry(node)
                        .or_insert_with(|| state(name));
                }
            }
        }
        let mut wiring = Vec::with_capacity(variables.len());
        for (host, name, variable) in variables {
            wiring.push((*host, variable, capture.slots.len()));
            let Some((msb, lsb)) = variable.range else {
                if variable.real
                    && circuit.mixed_signal_hosts[*host]
                        .digital_plan()
                        .signal(variable.signal)
                        .and_then(|signal| signal.kind.resolution())
                        == Some(DigitalRealResolution::FourState)
                {
                    capture.slot_states.insert(capture.slots.len(), state(name));
                }
                capture.slots.push(name.clone());
                continue;
            };
            let members: Vec<String> = if msb >= lsb {
                (lsb..=msb)
                    .rev()
                    .map(|index| format!("{name}[{index}]"))
                    .collect()
            } else {
                (msb..=lsb)
                    .map(|index| format!("{name}[{index}]"))
                    .collect()
            };
            debug_assert_eq!(members.len(), variable.slots());
            capture.slots.extend(members.iter().cloned());
            capture.buses.push(
                DigitalBusDeclaration::new(
                    name.clone(),
                    msb,
                    lsb,
                    members,
                    crate::analysis::transient::DigitalBusSource::Engine,
                )
                .map_err(|error| {
                    SimulationError::Circuit(format!("esave: HDL vector '{name}': {error}"))
                })?
                .with_coding(variable.coding)
                .with_layout(variable.layout.clone()),
            );
        }
        capture.traces = vec![None; capture.slots.len()];
        circuit.trace_hdl_variables(&wiring);
        capture.variables = variables.to_vec();
        Ok(capture)
    }

    /// Give every HDL signal the result traced, under each trace or bus name
    /// it kept, its declaration and drivers.
    #[cfg(feature = "veriloga")]
    pub(super) fn record_sources(
        &self,
        result: &mut TransientResult,
        circuit: &crate::circuit::CircuitData,
    ) {
        use crate::analysis::transient::{
            HdlDriverKind, HdlSourceLine, HdlTraceDriver, HdlTraceSource,
        };
        use rspice_veriloga::canonical_ir::digital::{DigitalProcessKind, DigitalSourceLine};
        let line = |line: DigitalSourceLine| HdlSourceLine {
            file: line.file.to_string(),
            line: line.line,
        };
        let published: std::collections::HashSet<&str> = result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .chain(
                result
                    .real_traces
                    .iter()
                    .map(|trace| trace.node_name.as_str()),
            )
            .chain(result.digital_buses.iter().map(|bus| bus.name.as_str()))
            .collect();
        let sources = circuit.hdl_trace_sources(&result.node_names, &self.variables, |name| {
            published.contains(name)
        });
        result.hdl_sources = sources
            .into_iter()
            .map(|(trace, source)| HdlTraceSource {
                trace,
                instance: source.instance,
                identifier: source.identifier,
                declaration: source.declaration.map(line),
                drivers: source
                    .drivers
                    .into_iter()
                    .filter_map(|driver| {
                        let kind = match driver.kind {
                            DigitalProcessKind::Initial | DigitalProcessKind::StaticInitializer => {
                                HdlDriverKind::Initial
                            }
                            DigitalProcessKind::Always => HdlDriverKind::Always,
                            DigitalProcessKind::ContinuousAssign => HdlDriverKind::Assign,
                            // Final procedures execute after the last accepted
                            // waveform sample and cannot drive the trace.
                            DigitalProcessKind::Final => return None,
                        };
                        Some(HdlTraceDriver {
                            scope: driver.scope,
                            kind,
                            source: driver.origin.map(line),
                        })
                    })
                    .collect(),
            })
            .collect();
    }

    /// The buses over the vector variables' bits.
    /// Each slot's trace name, and whether it records a real rather than a logic value.
    pub(super) fn slot_kinds(&self) -> Vec<(&str, bool)> {
        #[cfg(feature = "veriloga")]
        let reals = self.variables.iter().flat_map(|(_, _, variable)| {
            std::iter::repeat_n(variable.range.is_none() && variable.real, variable.slots())
        });
        #[cfg(not(feature = "veriloga"))]
        let reals = std::iter::empty();
        self.slots
            .iter()
            .map(String::as_str)
            .zip(reals)
            .chain(self.states().map(|state| (state.name.as_str(), false)))
            .collect()
    }

    fn states(&self) -> impl Iterator<Item = &RealState> {
        self.net_states.values().chain(self.slot_states.values())
    }

    pub(super) fn record_net_state(
        &mut self,
        result: &mut TransientResult,
        time: Value,
        node: usize,
        value: Value,
    ) -> usize {
        self.net_states
            .get_mut(&node)
            .map_or(0, |state| state.record(result, time, value))
    }

    pub(super) fn buses(&self) -> &[DigitalBusDeclaration] {
        &self.buses
    }

    /// Record what the variables published up to the accepted `time`, and
    /// their values there. Returns how many result values it added.
    pub(super) fn record(
        &mut self,
        result: &mut TransientResult,
        circuit: &mut crate::circuit::CircuitData,
        time: Value,
    ) -> usize {
        if self.slots.is_empty() {
            return 0;
        }
        self.points.clear();
        #[cfg(feature = "veriloga")]
        circuit.drain_hdl_variable_traces(time, &mut self.points);
        #[cfg(not(feature = "veriloga"))]
        let _ = (circuit, time);
        settle_trace_points(&mut self.points);
        let mut added = 0usize;
        for point in &self.points {
            if let crate::xspice::EventValue::Real(value) = point.value
                && let Some(state) = self.slot_states.get_mut(&point.node)
            {
                added = added.saturating_add(state.record(result, point.time, value));
            }
            let (Some(name), Some(trace)) =
                (self.slots.get(point.node), self.traces.get_mut(point.node))
            else {
                continue;
            };
            added = added.saturating_add(result.record_named_event_value(
                point.time,
                name,
                point.value,
                trace,
            ));
        }
        added
    }

    /// Mark every digital trace a variable publishes with the HDL's time
    /// precision, as the nets an HDL observes are marked. A real slot's
    /// index is into the real traces, which carry no precision; the name
    /// tells the two apart.
    #[cfg(feature = "veriloga")]
    pub(super) fn mark_precision(&self, result: &mut TransientResult, precision: Option<Value>) {
        let Some(precision) = precision else {
            return;
        };
        for state in self.states() {
            if let Some(index) = state.trace {
                result.digital_traces[index].hdl_time_precision = Some(precision);
            }
        }
        for (name, trace) in self.slots.iter().zip(&self.traces) {
            if let Some(trace) = trace
                .and_then(|index| result.digital_traces.get_mut(index))
                .filter(|trace| trace.node_name == *name)
            {
                trace.hdl_time_precision = Some(precision);
            }
        }
    }
}
