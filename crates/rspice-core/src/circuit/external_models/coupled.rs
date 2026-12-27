//! XSPICE participation in the circuit-owned HDL Active region.
//! Bindings describe original code-model outputs; resolved observations never
//! become drivers. The owner retains this participant for a complete settle
//! and includes its circuit state in the same trial as the HDL host.
use super::*;
use crate::xspice::DigitalValue;
use crate::xspice::event_scheduler::EventTarget;
#[cfg(test)]
use crate::xspice::verilog::host::DigitalHost;
use crate::xspice::verilog::host::{
    DigitalActiveExchange, DigitalActiveParticipant, DigitalRunError,
};
use crate::xspice::verilog::store::{ExternalBitDriverId, ExternalNetChange, ExternalRealDriverId};
use rspice_veriloga::canonical_ir::ids::DigitalSignalId;
use std::collections::{BTreeSet, VecDeque};

/// Immutable connections between physical circuit node identities and resolved
/// HDL bit groups and real signals. Driver indices match XspiceInstance::schedule_events.
#[derive(Clone, Debug)]
pub(crate) struct XspiceDigitalBindings {
    /// Index by terminal pair so crossing refinement never scans the circuit.
    pwl_sources: BTreeMap<(NodeId, NodeId), usize>,
    by_node: BTreeMap<NodeId, usize>,
    by_net: BTreeMap<usize, NodeId>,
    drivers: BTreeMap<EventTarget, ExternalBitDriverId>,
    /// Store driver id -> code-model owner and original port element.
    inout_observers: BTreeMap<usize, (usize, EventTarget)>,
    /// The drivers inserted converters put on each node: the analog side read
    /// back onto the net, never a driver beside the design.
    converter_drivers: BTreeMap<NodeId, Vec<ExternalBitDriverId>>,
    real_by_node: BTreeMap<NodeId, DigitalSignalId>,
    real_by_signal: BTreeMap<DigitalSignalId, NodeId>,
    real_drivers: BTreeMap<EventTarget, ExternalRealDriverId>,
    /// Receiving real driver id -> code-model owner and original port: told
    /// whether the net it samples into is driven by its own drivers.
    real_receivers: BTreeMap<usize, (usize, EventTarget)>,
}

impl XspiceDigitalBindings {
    pub(in crate::circuit) fn checkpoint_other_drivers(
        &self,
        owner: &crate::xspice::verilog::MixedDigitalCoordinator,
        target: &EventTarget,
    ) -> Result<Option<DigitalValue>, String> {
        if !self.by_node.contains_key(&target.node_id) {
            return Ok(None);
        }
        let driver = self
            .drivers
            .get(target)
            .ok_or("missing shared code-model driver")?;
        if self.inout_observers.get(&driver.index()).map(|(_, t)| t) != Some(target) {
            return Err("missing shared code-model inout observer".into());
        }
        owner
            .checkpoint_other_drivers(*driver)
            .map(Some)
            .ok_or_else(|| "restored HDL owner has no code-model inout observation".into())
    }

    pub(super) fn checkpoint_observations(
        &self,
        owner: &crate::xspice::verilog::MixedDigitalCoordinator,
    ) -> Result<Vec<(NodeId, crate::xspice::EventValue)>, String> {
        let mut bits = BTreeMap::new();
        let mut reals = BTreeMap::new();
        for (node, value) in owner
            .event_values()
            .filter(|(node, _)| self.by_node.contains_key(node))
        {
            if bits.insert(node, value).is_some_and(|old| old != value) {
                return Err("HDL aliases disagree at a bit node".into());
            }
        }
        for (node, value) in owner
            .real_event_values()
            .filter(|(node, _)| self.real_by_node.contains_key(node))
        {
            if reals
                .insert(node, value)
                .is_some_and(|old: f64| old.to_bits() != value.to_bits())
            {
                return Err("HDL aliases disagree at a real node".into());
            }
        }
        if bits.len() != self.by_node.len() || reals.len() != self.real_by_node.len() {
            return Err("restored HDL owner is missing a shared observation".into());
        }
        Ok(bits
            .into_iter()
            .map(|(node, value)| (node, crate::xspice::EventValue::Digital(value)))
            .chain(
                reals
                    .into_iter()
                    .map(|(node, value)| (node, crate::xspice::EventValue::Real(value))),
            )
            .collect())
    }

    pub(crate) fn enroll_circuit(
        circuit: &CircuitData,
        coordinator: &mut crate::xspice::verilog::MixedDigitalCoordinator,
    ) -> Result<Option<Self>, DigitalRunError> {
        let nets: Vec<_> = coordinator.event_bindings().collect();
        let bits = Self::enroll_with(circuit, &nets, |observed, drivers, inouts, bidis| {
            let ids = coordinator.attach_external_bits(observed, drivers)?;
            coordinator.observe_other_drivers(
                &inouts.iter().map(|&index| ids[index]).collect::<Vec<_>>(),
            )?;
            coordinator.segregate_external_bits(
                &bidis.iter().map(|&index| ids[index]).collect::<Vec<_>>(),
            )?;
            Ok(ids)
        })?;
        let offered: BTreeMap<_, _> = coordinator.real_event_bindings().iter().copied().collect();
        let mut connected = BTreeSet::new();
        let mut targets = Vec::new();
        let mut receivers = BTreeMap::new();
        for (index, instance) in circuit.xspice_instances.iter().enumerate() {
            instance.for_each_event_input_net(|kind, node| {
                if kind == EventInputKind::Real && offered.contains_key(&node) {
                    connected.insert(node);
                }
            });
            instance.for_each_real_output_driver(|target| {
                if offered.contains_key(&target.node_id) {
                    connected.insert(target.node_id);
                    if instance.receives_real_output(&target.port_name) {
                        receivers.insert(target.clone(), index);
                    }
                    targets.push(target);
                }
            });
        }
        if connected.is_empty() {
            return Ok(bits);
        }
        let mut result = bits.unwrap_or_else(|| Self {
            pwl_sources: BTreeMap::new(),
            by_node: BTreeMap::new(),
            by_net: BTreeMap::new(),
            drivers: BTreeMap::new(),
            inout_observers: BTreeMap::new(),
            converter_drivers: BTreeMap::new(),
            real_by_node: BTreeMap::new(),
            real_by_signal: BTreeMap::new(),
            real_drivers: BTreeMap::new(),
            real_receivers: BTreeMap::new(),
        });
        result.real_by_node = connected
            .into_iter()
            .map(|node| (node, offered[&node]))
            .collect();
        result.real_by_signal = result
            .real_by_node
            .iter()
            .map(|(&node, &signal)| (signal, node))
            .collect();
        targets.sort();
        let targets: Vec<_> = targets
            .into_iter()
            .map(|target| (offered[&target.node_id], target))
            .collect();
        let fallbacks: Vec<_> = targets
            .iter()
            .enumerate()
            .filter_map(|(slot, (_, target))| receivers.contains_key(target).then_some(slot))
            .collect();
        let ids = coordinator.attach_external_reals(
            &result.real_by_node.values().copied().collect::<Vec<_>>(),
            &targets,
            &fallbacks,
        )?;
        result.real_receivers = fallbacks
            .into_iter()
            .map(|slot| {
                let target = &targets[slot].1;
                (ids[slot].index(), (receivers[target], target.clone()))
            })
            .collect();
        result.real_drivers = targets
            .into_iter()
            .map(|(_, target)| target)
            .zip(ids)
            .collect();
        Ok(Some(result))
    }

    #[cfg(test)]
    pub(crate) fn enroll(
        circuit: &CircuitData,
        digital: &mut DigitalHost,
        nets: &[(NodeId, usize)],
    ) -> Result<Option<Self>, DigitalRunError> {
        Self::enroll_with(circuit, nets, |observed, drivers, inouts, bidis| {
            let ids = digital.attach_external_bits(observed, drivers)?;
            digital.observe_other_drivers(
                &inouts.iter().map(|&index| ids[index]).collect::<Vec<_>>(),
            )?;
            digital.segregate_external_bits(
                &bidis.iter().map(|&index| ids[index]).collect::<Vec<_>>(),
            )?;
            Ok(ids)
        })
    }

    fn enroll_with(
        circuit: &CircuitData,
        nets: &[(NodeId, usize)],
        attach: impl FnOnce(
            &[usize],
            &[(usize, EventTarget)],
            &[usize],
            &[usize],
        ) -> Result<Vec<ExternalBitDriverId>, DigitalRunError>,
    ) -> Result<Option<Self>, DigitalRunError> {
        let mut offered = BTreeMap::new();
        let mut net_ids = BTreeSet::new();
        for &(node, net) in nets {
            if node == 0 || offered.insert(node, net).is_some() || !net_ids.insert(net) {
                return Err(external_error(format!(
                    "shared code-model connections require distinct non-ground circuit nodes and bit groups; node {node}, group {net}"
                )));
            }
        }
        let mut connected = BTreeSet::new();
        let mut targets = Vec::new();
        let mut inout_sources = BTreeMap::new();
        let mut converter_targets = BTreeSet::new();
        for (index, instance) in circuit.xspice_instances.iter().enumerate() {
            instance.for_each_event_input_net(|kind, node| {
                if kind == EventInputKind::Digital && offered.contains_key(&node) {
                    connected.insert(node);
                }
            });
            let converter = crate::xspice::is_auto_bridge_name(&instance.name);
            instance.for_each_digital_output_driver(|target| {
                if offered.contains_key(&target.node_id) {
                    connected.insert(target.node_id);
                    if converter {
                        converter_targets.insert(target.clone());
                    }
                    if instance.ports().iter().any(|port| {
                        port.name == target.port_name
                            && port.direction == crate::xspice::PortDirection::InOut
                    }) {
                        inout_sources.insert(target.clone(), index);
                    }
                    targets.push(target);
                }
            });
        }
        if connected.is_empty() {
            return Ok(None);
        }
        let by_node: BTreeMap<_, _> = connected
            .into_iter()
            .map(|node| (node, offered[&node]))
            .collect();
        let by_net = by_node.iter().map(|(&node, &net)| (net, node)).collect();
        targets.sort();
        let targets: Vec<_> = targets
            .into_iter()
            .map(|target| (by_node[&target.node_id], target))
            .collect();
        let inouts: Vec<_> = targets
            .iter()
            .enumerate()
            .filter_map(|(index, (_, target))| inout_sources.contains_key(target).then_some(index))
            .collect();
        // A built-in bidirectional converter's A/D half drives the net's
        // receivers alone (LRM 2.4 section 7.8.4).
        let bidis: Vec<_> = inouts
            .iter()
            .copied()
            .filter(|&index| converter_targets.contains(&targets[index].1))
            .collect();
        let ids = attach(
            &by_node.values().copied().collect::<Vec<_>>(),
            &targets,
            &inouts,
            &bidis,
        )?;
        let inout_observers = inouts
            .into_iter()
            .map(|index| {
                let target = &targets[index].1;
                (ids[index].index(), (inout_sources[target], target.clone()))
            })
            .collect();
        let mut converter_drivers: BTreeMap<NodeId, Vec<ExternalBitDriverId>> = BTreeMap::new();
        for ((_, target), &id) in targets.iter().zip(&ids) {
            if converter_targets.contains(target) {
                converter_drivers
                    .entry(target.node_id)
                    .or_default()
                    .push(id);
            }
        }
        let sources = &circuit.voltage_sources;
        let pwl_sources = sources
            .source_specs
            .iter()
            .enumerate()
            .filter_map(|(i, spec)| {
                crate::circuit::inline_pwl_points(spec.as_ref()?)?;
                Some(((sources.node_pos[i], sources.node_neg[i]), i))
            })
            .collect();
        Ok(Some(Self {
            pwl_sources,
            by_node,
            by_net,
            inout_observers,
            converter_drivers,
            drivers: targets
                .into_iter()
                .map(|(_, target)| target)
                .zip(ids)
                .collect(),
            real_by_node: BTreeMap::new(),
            real_by_signal: BTreeMap::new(),
            real_drivers: BTreeMap::new(),
            real_receivers: BTreeMap::new(),
        }))
    }
    pub(crate) fn contains_node(&self, node: NodeId) -> bool {
        self.by_node.contains_key(&node)
    }
    /// The drivers inserted converters put on the shared node `node`: an
    /// analog-to-digital converter's output and a bidirectional converter's
    /// receiving half. They carry the analog side back onto the net, so a
    /// converter reading the net's drive leaves them out, its own receiving
    /// half among them.
    /// Whether an XSPICE output other than an inserted connect converter
    /// drives an HDL net or real. A converter's A/D half reads the candidate's
    /// analog solution, which a digital time step cannot move, so only such an
    /// output can answer an HDL change inside the step.
    pub(crate) fn drives_from_code_models(&self) -> bool {
        !self.real_drivers.is_empty()
            || self.drivers.len() > self.converter_drivers.values().map(Vec::len).sum::<usize>()
    }

    pub(crate) fn converter_drivers(&self, node: NodeId) -> &[ExternalBitDriverId] {
        self.converter_drivers.get(&node).map_or(&[], Vec::as_slice)
    }
    /// Whether a code model the deck names drives the shared node `node`
    /// through an output port: not an inserted converter, and not a
    /// bidirectional converter's receiving half, which is the design's own
    /// port read back.
    pub(crate) fn code_model_drives(&self, node: NodeId) -> bool {
        let converters = self.converter_drivers(node);
        self.drivers.iter().any(|(target, driver)| {
            target.node_id == node
                && !self.inout_observers.contains_key(&driver.index())
                && !converters.contains(driver)
        })
    }
    pub(crate) fn contains_real_node(&self, node: NodeId) -> bool {
        self.real_by_node.contains_key(&node)
    }
}

/// What a receiving real driver is told about its net: high impedance while
/// the net's own drivers have not driven it, a strong one once they have.
fn drive_state(driven: bool) -> DigitalValue {
    if driven {
        DigitalValue::one()
    } else {
        DigitalValue::high_z()
    }
}

fn external_error(detail: impl Into<String>) -> DigitalRunError {
    DigitalRunError::ExternalExecution {
        detail: detail.into(),
    }
}
fn model_error(error: impl std::fmt::Display) -> crate::xspice::CmError {
    crate::xspice::CmError::EvaluationError(error.to_string())
}

/// Borrowed code-model side of one candidate. Creating this object does not
/// advance state. Each callback executes at most one model dispatch wave, then
/// yields so the HDL host can run newly activated processes before later regions.
pub(crate) struct XspiceDigitalParticipant<'a> {
    circuit: &'a mut CircuitData,
    bindings: &'a XspiceDigitalBindings,
    solution: &'a [Value],
    time: Value,
    timestep: Value,
    analysis: crate::xspice::AnalysisType,
    phase: crate::xspice::EvaluationPhase,
    coefficients: crate::numerics::integration::CompanionCoefficients,
    xyce_one_step_order2: bool,
    wave: Option<XspiceActiveWave>,
    pending: VecDeque<ExternalNetChange>,
    initialized: bool,
    analog_boundaries_ready: bool,
    interpolating: bool,
    interpolation_endpoint_window: f64,
    /// Node rows an earlier pass of this same candidate moved, and with them
    /// the fact that there *was* an earlier pass. Empty and `None` for the
    /// opening pass, which is the ordinary case.
    projected: &'a [NodeId],
    resettling: bool,
}

impl<'a> XspiceDigitalParticipant<'a> {
    fn adc_pwl_source(&self, instance: usize, port: &str, element: usize) -> Option<(usize, f64)> {
        use crate::xspice::PortConnection;
        let adc = self.circuit.xspice_instances.get(instance)?;
        if adc.model_name() != "adc_bridge" {
            return None;
        }
        let (p, n) = match adc.connection(port)? {
            PortConnection::Analog(node) => (*node, 0),
            PortConnection::Differential(p, n) => (*p, *n),
            PortConnection::AnalogVector(nodes) => (*nodes.get(element)?, 0),
            PortConnection::TypedAnalogVector(inputs) => {
                inputs.get(element)?.voltage_control_nodes()?
            }
            _ => return None,
        };
        let sources = &self.bindings.pwl_sources;
        sources
            .get(&(p, n))
            .map(|&i| (i, 1.0))
            .or_else(|| sources.get(&(n, p)).map(|&i| (i, -1.0)))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        circuit: &'a mut CircuitData,
        bindings: &'a XspiceDigitalBindings,
        solution: &'a [Value],
        time: Value,
        timestep: Value,
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
        companion: XspiceCompanionPolicy<'_>,
    ) -> Self {
        Self {
            circuit,
            bindings,
            solution,
            time,
            timestep,
            analysis,
            phase,
            coefficients: *companion.coefficients,
            xyce_one_step_order2: companion.xyce_one_step_order2,
            wave: None,
            pending: VecDeque::new(),
            initialized: false,
            analog_boundaries_ready: false,
            interpolating: false,
            interpolation_endpoint_window: 0.0,
            projected: &[],
            resettling: false,
        }
    }

    /// Continue one candidate whose solution a voltage projection moved.
    ///
    /// The wave comes back in so that the models' accumulated analog
    /// transitions and the pass counter survive the projection, and `projected`
    /// names the node rows that moved. Together they make the re-settle
    /// dispatch exactly the instances whose inputs are now stale instead of
    /// re-running every instance's accepted-phase evaluation at a timepoint it
    /// has already been evaluated at.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume(
        circuit: &'a mut CircuitData,
        bindings: &'a XspiceDigitalBindings,
        solution: &'a [Value],
        time: Value,
        timestep: Value,
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
        companion: XspiceCompanionPolicy<'_>,
        wave: Option<XspiceActiveWave>,
        projected: &'a [NodeId],
    ) -> Self {
        let mut resumed = Self::new(
            circuit, bindings, solution, time, timestep, analysis, phase, companion,
        );
        // Owed before the settle begins, because a resumed wave never reopens
        // and `begin_xspice_active_wave` — the other place these marks are
        // laid down — is what clears the pending flags.
        resumed
            .circuit
            .record_xspice_analog_input_dispatch(projected);
        resumed.initialized = wave.is_some();
        resumed.wave = wave;
        resumed.projected = projected;
        resumed.resettling = true;
        resumed
    }

    /// Hand the candidate's Active wave back to the projection loop.
    pub(crate) fn into_wave(self) -> Option<XspiceActiveWave> {
        self.wave
    }

    /// Whether a queued code-model event this candidate has already passed was
    /// one the analog solver could have opened a wave at.
    ///
    /// The event's own scheduler owns its exact time and its ordering; the
    /// analog solver owes it only a timepoint at or after it. An event a whole
    /// hard-minimum step or more after the accepted analog time is reachable:
    /// the stepper had a legal interval to it and did not take it, which is
    /// the synchronization fault `settle_active` refuses. One closer than that
    /// is not reachable at all — there is no analog instant between the
    /// accepted point and it — so it is delivered at the timepoint the stepper
    /// did land on, which is where `engine::transient`'s
    /// `landed_veriloga_event_time` coalesces it (`accepted + hard_min`) and
    /// where `step_xspice_active_wave_with_resolver` drains it in queue order.
    /// Refusing that one would end a run over a schedule the analog side is
    /// simply too coarse to resolve: a 1 ps gate delay — ngspice's clamped
    /// minimum — under the 10 ps minimum a one-second maximum timestep leaves
    /// the solver.
    ///
    /// This is the mixed half's rule, on the other kernel's queue:
    /// `xspice::verilog::mixed::shared::MixedDigitalCoordinator::activation_was_reachable`
    /// and `MixedSignalHost::begin_trial_with_integration_rules`' contract
    /// state it for HDL activations, against the same floor
    /// `CircuitScheduler::set_analog_step_floor` stores for both. A zero
    /// floor means no solver has declared one — a directly driven participant,
    /// or an analysis that never set it — and then every event stepped past is
    /// a fault, as it was before either half had a floor.
    ///
    /// The accepted time is the candidate's own start, `time - timestep`:
    /// `settle_active` already refuses physical work outside
    /// `[time - timestep, time]`, so that difference is the interval the
    /// stepper chose, and there is no earlier instant for an event to have
    /// been landed on.
    ///
    /// The same floor closes the other end: a reachable event less than one
    /// floor before the timepoint the stepper did land on is that timepoint
    /// (`numerics::integration::coincides_before`), and `settle_active`
    /// delivers it there too.
    fn event_was_reachable(&self, due: Value) -> bool {
        let floor = self.circuit.scheduler.analog_step_floor();
        !floor.is_finite() || floor <= 0.0 || due - (self.time - self.timestep) >= floor
    }
}

impl DigitalActiveParticipant for XspiceDigitalParticipant<'_> {
    /// A code model's state can change with what the HDL drives it and come
    /// back into the step later; a connect converter's cannot.
    fn holds_hidden_step_state(&self) -> bool {
        self.bindings.drives_from_code_models()
    }

    fn prepare_interpolated_execution(
        &mut self,
        endpoint_window: f64,
    ) -> Result<(), DigitalRunError> {
        self.interpolating = true;
        self.interpolation_endpoint_window = endpoint_window;
        let sources = self.circuit.current_sources.values_at_time(self.time);
        self.circuit.ensure_xspice_event_dispatch();
        let dispatch = self
            .circuit
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch");
        // A transition is published on an analog output, and only an instance
        // with an analog terminal has one.
        let transitions = dispatch
            .analog_stamp_instances()
            .iter()
            .flat_map(|&index| {
                self.circuit.xspice_instances[index as usize].analog_output_transitions()
            })
            .collect();
        let values = &self.circuit.scheduler.xspice_event_values;
        for &index in dispatch.threshold_instances(&self.circuit.xspice_instances) {
            self.circuit.xspice_instances[index as usize]
                .make_mut()
                .update_inputs_with_analog_transitions(
                    self.solution,
                    self.circuit.num_nodes,
                    XspiceEventInputs {
                        digital_values: &values.digital_values,
                        digital_event_times: &values.digital_event_times,
                        event_total_loads: &self.circuit.xspice_event_loads,
                        real_values: &values.real_values,
                        real_event_times: &values.real_event_times,
                    },
                    &sources,
                    &transitions,
                )
                .map_err(|error| external_error(error.to_string()))?;
        }
        Ok(())
    }

    fn next_event_time(&self) -> Option<f64> {
        self.circuit.scheduler.xspice_event_queue.next_event_time()
    }

    fn analog_feedback_pending(&self) -> bool {
        self.wave.as_ref().is_some_and(|wave| wave.analog_feedback)
    }

    fn analog_threshold_sample(
        &self,
        instance: usize,
        port: &str,
        element: usize,
        threshold: usize,
    ) -> Option<f64> {
        self.circuit
            .xspice_instances
            .get(instance)?
            .analog_threshold_sample(port, element, threshold)
    }

    fn analog_threshold_segment(
        &self,
        instance: usize,
        port: &str,
        element: usize,
        at: f64,
    ) -> Option<[(f64, f64); 2]> {
        let (i, sign) = self.adc_pwl_source(instance, port, element)?;
        Some(
            self.circuit
                .voltage_sources
                .pwl_interval(i, at)?
                .points
                .map(|(t, v)| (t, sign * v)),
        )
    }

    fn locate_analog_crossing(
        &mut self,
        instance: usize,
        port: &str,
        element: usize,
        threshold: usize,
        crossing: Option<(f64, crate::xspice::DigitalState, f64)>,
    ) {
        let crossing = crossing.map(|(time, state, threshold)| crate::xspice::LocatedCrossing {
            time,
            state,
            threshold,
        });
        if let Some(converter) = self.circuit.xspice_instances.get(instance)
            && converter.located_crossing_differs(port, element, threshold, crossing)
        {
            let roundoff = crossing
                .and_then(|root| {
                    let (i, sign) = self.adc_pwl_source(instance, port, element)?;
                    self.circuit
                        .voltage_sources
                        .pwl_interval(i, root.time)?
                        .crossing_roundoff(root.time, sign * root.threshold)
                })
                .unwrap_or_default();
            self.circuit.xspice_instances[instance]
                .make_mut()
                .set_located_crossing_with_roundoff(port, element, threshold, crossing, roundoff);
        }
    }

    fn analog_boundaries_ready(&mut self) -> bool {
        if self.analog_boundaries_ready {
            return false;
        }
        self.analog_boundaries_ready = true;
        self.circuit.ensure_xspice_event_dispatch();
        let converters = self
            .circuit
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch")
            .threshold_instances(&self.circuit.xspice_instances);
        for &index in converters {
            self.circuit.xspice_dispatch_pending.insert(index as usize);
        }
        !converters.is_empty()
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        let physical = exchange.physical_seconds();
        let physical = if self.interpolating
            && physical.is_finite()
            && physical <= self.time
            && self.time - physical <= self.interpolation_endpoint_window
        {
            self.time
        } else {
            physical
        };
        if !physical.is_finite() || physical > self.time || physical < self.time - self.timestep {
            return Err(external_error(format!(
                "code-model Active work at {physical:.16e}s is outside candidate interval [{:.16e}, {:.16e}]s",
                self.time - self.timestep,
                self.time,
            )));
        }
        if self.wave.as_ref().is_none_or(|wave| wave.time != physical) {
            if !self.pending.is_empty()
                || self.wave.as_ref().is_some_and(|wave| physical < wave.time)
            {
                return Err(external_error(
                    "code-model physical time cannot advance with pending shared-net observations or move backwards within one candidate",
                ));
            }
            // See `Self::event_was_reachable`: only an event the stepper had a
            // legal interval to and skipped anyway is a lost breakpoint. One
            // less than a floor before this timepoint was not skipped: it is
            // this instant computed another way (a clock edge summed period by
            // period against a `.tran` stop time on the same edge), so it is
            // delivered here, by the rule every scheduler shares.
            if let Some(due) = self.circuit.scheduler.xspice_event_queue.next_event_time()
                && due < physical
                && self.event_was_reachable(due)
                && !crate::numerics::integration::coincides_before(
                    due,
                    physical,
                    self.circuit.scheduler.analog_step_floor(),
                )
                && !(self.interpolating && physical - due <= self.interpolation_endpoint_window)
            {
                return Err(external_error(format!(
                    "missed code-model breakpoint at {due:.16e}s before shared Active work at {physical:.16e}s"
                )));
            }
            let mut wave = self
                .circuit
                .begin_xspice_active_wave(
                    physical,
                    self.timestep - (self.time - physical),
                    self.analysis,
                    self.phase,
                    XspiceCompanionPolicy {
                        coefficients: &self.coefficients,
                        xyce_one_step_order2: self.xyce_one_step_order2,
                    },
                )
                .map_err(|error| external_error(error.to_string()))?;
            // A caller holds the rollback image of every instance -- the
            // trial's own capture, or the acceptance barrier around it -- and
            // restores all of them before anything reads a failed one, exactly
            // as on the standalone path. The per-model context backup would
            // restore the same state a second time.
            wave.restored_by_caller = true;
            wave.at_candidate = physical == self.time;
            if self.interpolating && physical < self.time {
                wave.interpolated = true;
                wave.skip_opening_dispatch();
            }
            if self.resettling {
                // Opening a wave resets the pending flags, so the projection's
                // marks are laid down again behind it.
                wave.skip_opening_dispatch();
                let projected = self.projected;
                self.circuit.record_xspice_analog_input_dispatch(projected);
                // Only the marked instances run in the new wave, so what the
                // unmarked ones published has to come with it or a marked
                // reader loses a transition it could see before the reopen.
                if let Some(previous) = self.wave.as_ref() {
                    wave.inherit_analog_transitions(previous);
                }
            }
            self.wave = Some(wave);
        }
        self.pending.extend(exchange.take_event_changes());
        let wave = self.wave.as_mut().expect("prepared physical Active wave");
        let hold = !self.analog_boundaries_ready || wave.interpolated;
        if wave.defer_mixed_adc && !hold {
            wave.adcs_released_in = Some(wave.pass);
        }
        wave.defer_mixed_adc = hold;
        if !self.initialized {
            // An undriven shared bit starts at Z. Seed missing observation
            // entries from the state preceding the first journaled publication,
            // so an input-only XSPICE endpoint sees an explicit value too.
            let mut initial = Vec::new();
            for (&node, &net) in &self.bindings.by_node {
                if !self
                    .circuit
                    .scheduler
                    .xspice_event_values
                    .digital_values
                    .contains_key(&node)
                {
                    let value = match self.pending.iter().find_map(|change| match change {
                        ExternalNetChange::Bits(change) if change.net == net => {
                            Some(change.previous)
                        }
                        _ => None,
                    }) {
                        Some(value) => value,
                        None => exchange.read_net(net)?,
                    };
                    initial.push((node, value));
                }
            }
            self.circuit
                .observe_xspice_shared_digital_inputs(wave, &initial);
            let mut initial_real = Vec::new();
            for (&node, &signal) in &self.bindings.real_by_node {
                if !self
                    .circuit
                    .scheduler
                    .xspice_event_values
                    .real_values
                    .contains_key(&node)
                {
                    let value = self
                        .pending
                        .iter()
                        .find_map(|change| match change {
                            ExternalNetChange::Real {
                                signal: changed,
                                previous,
                                ..
                            } if *changed == signal => Some(*previous),
                            _ => None,
                        })
                        .or_else(|| exchange.read_real_signal(signal))
                        .ok_or_else(|| external_error("missing linked real signal"))?;
                    initial_real.push((node, value));
                }
            }
            self.circuit
                .observe_xspice_shared_real_inputs(wave, &initial_real);
            for (&id, (owner, target)) in &self.bindings.inout_observers {
                let value = self
                    .pending
                    .iter()
                    .find_map(|change| match change {
                        ExternalNetChange::DriverInput {
                            driver, previous, ..
                        } if driver.index() == id => Some(*previous),
                        _ => None,
                    })
                    .map(Ok)
                    .unwrap_or_else(|| {
                        exchange.read_other_drivers(self.bindings.drivers[target])
                    })?;
                self.circuit
                    .observe_xspice_shared_inout(wave, *owner, target, value);
            }
            for (&id, (owner, target)) in &self.bindings.real_receivers {
                // A pending change is the net starting to be driven, so the
                // receiver starts from undriven.
                let driven = self
                    .pending
                    .iter()
                    .find_map(|change| match change {
                        ExternalNetChange::RealDrive { driver, driven, .. }
                            if driver.index() == id =>
                        {
                            Some(!*driven)
                        }
                        _ => None,
                    })
                    .map(Ok)
                    .unwrap_or_else(|| {
                        exchange.read_real_drive(self.bindings.real_drivers[target])
                    })?;
                self.circuit
                    .observe_xspice_shared_inout(wave, *owner, target, drive_state(driven));
            }
            self.initialized = true;
        }
        let mut observed = Vec::new();
        let mut observed_real = Vec::new();
        wave.inputs_from_hdl |= !self.pending.is_empty();
        while let Some(change) = self.pending.pop_front() {
            match change {
                ExternalNetChange::Bits(change) => {
                    let node = self
                        .bindings
                        .by_net
                        .get(&change.net)
                        .copied()
                        .ok_or_else(|| {
                            external_error(format!(
                                "unbound code-model observation for bit group {}",
                                change.net
                            ))
                        })?;
                    observed.push((node, change.value));
                }
                ExternalNetChange::DriverInput { driver, value, .. } => {
                    let (owner, target) = self
                        .bindings
                        .inout_observers
                        .get(&driver.index())
                        .ok_or_else(|| {
                            external_error(format!("unbound inout observer {}", driver.index()))
                        })?;
                    self.circuit
                        .observe_xspice_shared_inout(wave, *owner, target, value);
                }
                ExternalNetChange::Real { signal, value, .. } => {
                    let node = self
                        .bindings
                        .real_by_signal
                        .get(&signal)
                        .copied()
                        .ok_or_else(|| {
                            external_error(format!(
                                "unbound code-model real observation for signal {signal}"
                            ))
                        })?;
                    observed_real.push((node, value));
                }
                ExternalNetChange::RealDrive { driver, driven, .. } => {
                    let (owner, target) = self
                        .bindings
                        .real_receivers
                        .get(&driver.index())
                        .ok_or_else(|| {
                            external_error(format!("unbound real receiver {}", driver.index()))
                        })?;
                    self.circuit.observe_xspice_shared_inout(
                        wave,
                        *owner,
                        target,
                        drive_state(driven),
                    );
                }
            }
            if self
                .pending
                .front()
                .is_none_or(|next| next.starts_publication())
            {
                break;
            }
        }
        self.circuit
            .observe_xspice_shared_digital_inputs(wave, &observed);
        self.circuit
            .observe_xspice_shared_real_inputs(wave, &observed_real);
        let mut resolver = SharedResolver {
            bindings: self.bindings,
            exchange,
        };
        let more = self
            .circuit
            .step_xspice_active_wave_with_resolver(wave, self.solution, &mut resolver)
            .map_err(|error| external_error(error.to_string()))?;
        Ok(more || !self.pending.is_empty())
    }
}

struct SharedResolver<'a, 'host> {
    bindings: &'a XspiceDigitalBindings,
    exchange: &'a mut DigitalActiveExchange<'host>,
}
impl XspiceDigitalResolver for SharedResolver<'_, '_> {
    fn owns(&self, node: NodeId) -> bool {
        self.bindings.by_node.contains_key(&node)
    }
    fn hdl_drive(&self, node: NodeId) -> Option<crate::xspice::verilog::store::BitDrive> {
        let &net = self.bindings.by_node.get(&node)?;
        self.exchange
            .read_net_drive(net, self.bindings.converter_drivers(node))
    }
    fn owns_real(&self, node: NodeId) -> bool {
        self.bindings.real_by_node.contains_key(&node)
    }
    fn publish(
        &mut self,
        drivers: &[(EventTarget, DigitalValue)],
        real_drivers: &[(EventTarget, Value)],
        resolved: &mut Vec<(NodeId, DigitalValue)>,
        resolved_real: &mut Vec<(NodeId, Value)>,
    ) -> crate::xspice::CmResult<()> {
        let mut bank = Vec::with_capacity(drivers.len());
        let mut nodes = BTreeSet::new();
        for (target, value) in drivers {
            let Some(&id) = self.bindings.drivers.get(target) else {
                return Err(model_error(format!(
                    "undeclared code-model output driver {}.{}[{}] on shared node {}",
                    target.instance, target.port_name, target.driver_index, target.node_id,
                )));
            };
            bank.push((id, *value));
            nodes.insert(target.node_id);
        }
        // Validate every original driver before publishing any vector element.
        let mut real_bank = Vec::with_capacity(real_drivers.len());
        let mut real_nodes = BTreeSet::new();
        for (target, value) in real_drivers {
            let id = self
                .bindings
                .real_drivers
                .get(target)
                .copied()
                .ok_or_else(|| {
                    model_error(format!(
                        "undeclared code-model real output driver {}.{}[{}]",
                        target.instance, target.port_name, target.driver_index
                    ))
                })?;
            real_bank.push((id, *value));
            real_nodes.insert(target.node_id);
        }
        self.exchange
            .drive_bank(&bank, &real_bank)
            .map_err(model_error)?;
        for node in nodes {
            resolved.push((
                node,
                self.exchange
                    .read_net(self.bindings.by_node[&node])
                    .map_err(model_error)?,
            ));
        }
        for node in real_nodes {
            let value = self
                .exchange
                .read_real_signal(self.bindings.real_by_node[&node])
                .ok_or_else(|| model_error("missing shared real net"))?;
            resolved_real.push((node, value));
        }
        Ok(())
    }
}
