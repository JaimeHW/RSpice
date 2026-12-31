//! Attaching externally defined devices to a [`CircuitData`].
//!
//! The integration surface for models the core does not implement itself:
//! XSPICE code-model instances, JIT-compiled Verilog-A devices, and the
//! checked-in generated Verilog-A built-ins. Each family needs the same
//! things — instance registration, matrix and RHS contributions folded in
//! only where the device actually has entries, and timestep acceptance that
//! propagates the device's own breakpoint requests back to the integrator.
//!
//! The code models are many and an event reaches few of them, so no pass a
//! timepoint makes over them asks every one: the opening pass of a settle, the
//! commit and the breakpoint drain visit the instances the record in
//! [`XspiceInstances`] names, and the output projection the ones with an
//! analog output.

#[cfg(all(test, feature = "veriloga"))]
#[path = "external_models/coupled_tests.rs"]
mod coupled_tests;

#[cfg(test)]
#[path = "external_models/event_checkpoint_tests.rs"]
mod event_checkpoint_tests;

#[cfg(feature = "veriloga")]
mod coupled;
#[cfg(feature = "veriloga")]
pub(crate) use coupled::{XspiceDigitalBindings, XspiceDigitalParticipant};
mod instances;
use instances::InstanceRollback;
pub(crate) use instances::{
    InstanceSet as XspiceInstanceSet, XspiceInstanceImage, XspiceInstances,
};

use super::scheduler;
use super::*;
use crate::event_net::EventOnlyNetKind;
use crate::xspice::{
    EventInputKind, SharedXspiceEventQueue, SharedXspiceEventValues, XspiceEventInputs,
    XspiceInstanceCheckpoint,
};
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
use std::collections::BTreeMap;

/// Who a scheduled activation belongs to, for a diagnostic that has to name
/// it.
///
/// Three kinds of scheduler queue activations the transient stepper lands
/// points for — a Verilog-A/AMS instance, a code model on an event net shared
/// with one, and a generated built-in device's timer — and a refusal that
/// called any of them by another's name would send its reader to the wrong
/// half of the deck. The noun travels with the name so that the message does
/// not have to guess which it has.
///
/// Borrowed, not rendered: this is produced once per accepted transient point
/// and turned into a string only on the way to a report or a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScheduleOwner<'a> {
    /// What kind of thing owns the schedule, spelled as the diagnostic says
    /// it.
    kind: &'static str,
    /// The deck name of the instance.
    name: &'a str,
}

impl<'a> ScheduleOwner<'a> {
    /// A standalone device, a mixed instance's analog half, and the process
    /// queue its discrete half schedules into are one kind of thing to the
    /// reader of a refusal.
    pub(super) fn veriloga(name: &'a str) -> Self {
        Self {
            kind: "Verilog-A/AMS instance",
            name,
        }
    }

    /// A code model, named as a code model: a refusal that called one a
    /// Verilog-A module would send its reader to the wrong half of a coupled
    /// deck.
    pub(super) fn code_model(name: &'a str) -> Self {
        Self {
            kind: "code-model instance",
            name,
        }
    }

    /// The subject of a diagnostic about this owner's schedule.
    pub(crate) fn subject(self) -> String {
        let Self { kind, name } = self;
        format!("{kind} '{name}'")
    }

    /// The deck name of the instance that owns the schedule.
    pub(crate) const fn name(&self) -> &'a str {
        self.name
    }
}

/// The owner of an activation queued by any of the Verilog-A/AMS schedulers:
/// a standalone device, a mixed instance's analog half, and the process queue
/// its discrete half schedules into are one kind of thing to the reader of a
/// refusal.
#[cfg(feature = "veriloga")]
fn veriloga_schedule_owner(name: &str) -> ScheduleOwner<'_> {
    ScheduleOwner::veriloga(name)
}

/// Keep the earlier of the activation held so far and one more candidate.
///
/// Shared by the arms of [`CircuitData::veriloga_scheduled_activation`] so
/// that every scheduler is folded on one rule: strictly after the accepted
/// point, finite, earliest wins, and the first to claim a time keeps it.
fn fold_scheduled_activation<'a>(
    owner: &mut Option<(Option<ScheduleOwner<'a>>, Value)>,
    candidate: Option<(Option<ScheduleOwner<'a>>, Value)>,
    accepted_time: Value,
) {
    let Some((instance, target)) = candidate else {
        return;
    };
    if !target.is_finite() || target <= accepted_time {
        return;
    }
    if owner
        .as_ref()
        .is_none_or(|(_, earliest)| target < *earliest)
    {
        *owner = Some((instance, target));
    }
}

/// A resumable XSPICE Active settle at one physical candidate. Pending
/// dispatch flags stay with the circuit; transition observations and source
/// samples remain here across yields to another event participant.
#[derive(Clone)]
pub(crate) struct XspiceActiveWave {
    time: Value,
    timestep: Value,
    analysis: crate::xspice::AnalysisType,
    phase: crate::xspice::EvaluationPhase,
    coefficients: crate::numerics::integration::CompanionCoefficients,
    xyce_one_step_order2: bool,
    /// The window the wave's code models count as the current instant
    /// ([`crate::xspice::CmContext::is_due`]).
    coincidence: Value,
    /// The wave is a Newton load of an operating-point solve
    /// ([`crate::xspice::CmContext::is_dc_operating_point`]).
    operating_point_load: bool,
    current_source_values: Vec<Value>,
    analog_transitions: crate::xspice::AnalogTransitionMap,
    pass: usize,
    /// Mixed input converters wait until the trial records physical roots.
    defer_mixed_adc: bool,
    /// The pass that first ran the mixed input converters this wave held
    /// back. Their first outputs open the network's settle in a later pass,
    /// as an A/D's first output opens ngspice's event iteration
    /// (xspice/evt/evtop.c): the passes spent waiting on the analog
    /// boundaries are not the code models' to bound.
    adcs_released_in: Option<usize>,
    /// Interior observation waves execute event-only models. Physical fanout
    /// is returned to the circuit solver before any analog model evaluates.
    interpolated: bool,
    /// The wave evaluates the point the step ends at, not an instant inside
    /// the step: only there do two evaluations make two Newton iterates.
    at_candidate: bool,
    analog_feedback: bool,
    /// The caller holds an image of every instance this wave evaluates and
    /// restores it if the wave fails, reading nothing from the instances in
    /// between. Set only by the standalone XSPICE acceptance, whose rollback
    /// image restores every instance on any failure.
    restored_by_caller: bool,
    /// The pass about to run carries values an HDL design drove onto shared
    /// nets (set where they are observed). The design settles in delta cycles
    /// of its own, each handing the code models one pass, and how long it
    /// takes is not this network's to bound: the passes are counted again
    /// from here (see `max_event_passes`).
    inputs_from_hdl: bool,
    /// The latest instant an event of this wave was drained at. A pass
    /// that drains a later one starts a settle of that instant (see
    /// `max_event_passes`).
    settle_instant: Value,
}

impl XspiceActiveWave {
    /// Open this wave past its blanket opening dispatch.
    ///
    /// The opening pass of a wave evaluates every registered instance, because
    /// a wave normally opens at a timepoint no instance has been evaluated at.
    /// A candidate that re-settles — the accepted step's voltage-projection
    /// loop, which re-runs the boundary after moving the solution — is not
    /// that: every instance has already run at this timepoint, and running
    /// them again is not a second look at the same question but a second
    /// execution of the same accepted-phase side effects. Past the opening
    /// pass the wave dispatches only what an event or a moved analog input
    /// marked, which is the set whose answer can actually have changed.
    #[cfg(feature = "veriloga")]
    pub(crate) fn skip_opening_dispatch(&mut self) {
        self.pass = self.pass.max(1);
    }

    /// Keep the transitions a wave published when a re-settling candidate
    /// reopens it at another physical time.
    ///
    /// A wave that opens past its opening dispatch runs only the instances an
    /// event or the projection marked. Everything else keeps the answer it
    /// gave in the wave being replaced -- including the analog transitions its
    /// readers take out of this map -- so dropping them would leave an
    /// unmarked instance's transition invisible to a marked reader that had
    /// seen it a moment earlier. An entry the new wave publishes describes
    /// this physical time and wins.
    #[cfg(feature = "veriloga")]
    pub(crate) fn inherit_analog_transitions(&mut self, previous: &Self) {
        for (key, transition) in &previous.analog_transitions {
            self.analog_transitions.entry(*key).or_insert(*transition);
        }
    }
}

/// Copy-on-write event/model state staged by circuit probe/acceptance transactions.
/// Dispatch topology is immutable, and per-evaluation scratch is recomputed.
///
/// Ends in [`CircuitData::commit_xspice_acceptance`] or
/// [`CircuitData::restore_xspice_acceptance`].
pub(crate) struct XspiceAcceptanceRollback {
    instances: InstanceRollback,
    values: SharedXspiceEventValues,
    queue: SharedXspiceEventQueue,
    error: Option<String>,
}

/// Everything one XSPICE trial evaluation can write, and nothing else.
///
/// A Newton trial stamp evaluates code models at a point the solver may
/// discard, so what it wrote has to be put back. The set it writes is this
/// triple: the instances and their contexts, the six resolved-value maps, and
/// the event scheduler. Each of the three is copy-on-write, so capturing them
/// costs a real copy only where the trial actually writes, and the instances'
/// handles too are saved only as they are written ([`InstanceRollback`]).
///
/// The trial used to undo itself with a whole-circuit device image
/// ([`CircuitData::nonlinear_state_snapshot`]) instead — every capacitor,
/// inductor, diode, BJT, MOSFET table, behavioural source and Verilog-A
/// device, cloned outright once per Newton iteration of every step of every
/// deck holding a code model, to restore three fields none of those devices
/// appear in. The trial cannot reach them: it early-returns unless XSPICE
/// evaluation is independent of the shared event nets, and the only thing it
/// calls between capture and restore is the code-model evaluation and the
/// XSPICE matrix stamp.
///
/// `xspice_evaluation_error` is deliberately not part of this: the image the
/// device snapshot restored did not carry it either, so an evaluation failure
/// inside a trial stays reported rather than being swallowed with the state.
///
/// An instance whose transient probes run on the live instance
/// ([`crate::xspice::XspiceInstance::runs_probe_on_live_instance`]) has no
/// entry: the trial writes nothing to it that the next evaluation does not
/// overwrite, and holding a reference here would make that write copy the
/// whole instance only to drop the copy again at the restore.
pub(crate) struct XspiceTrialState {
    instances: InstanceRollback,
    values: SharedXspiceEventValues,
    queue: SharedXspiceEventQueue,
}

/// The code-model outputs of the two most recent Newton iterates at one
/// candidate point.
///
/// These are the operands of [`CircuitData::xspice_converged`], and they
/// cannot live in the instances. Every transient Newton probe is evaluated and
/// then rolled back to the pre-trial image ([`XspiceTrialState`]), so by the
/// time anything asks, an instance's own `value`/`prev_value` pair is the
/// accepted point compared against itself — a term that reads `true` at every
/// iteration of every timepoint and can never certify that anything stopped
/// moving. Holding the pair here, on the circuit and outside every rollback
/// image, is what makes the question answerable.
///
/// `candidate_time` is the point the two iterates were evaluated at. A
/// different candidate is a different question, so the pair is dropped rather
/// than compared across timepoints; so does acceptance, and so does any
/// wholesale restore of the instances.
#[derive(Debug, Clone, Default)]
pub(crate) struct XspiceOutputIterates {
    candidate_time: Value,
    /// Outputs of the most recent iterate: instance by instance in
    /// registration order, port by port in declaration order.
    current: Vec<Value>,
    /// The same, for the iterate before it at `candidate_time`.
    previous: Vec<Value>,
    have_current: bool,
    have_previous: bool,
    /// Where the rate-limited outputs stood at the last iterate. A joint
    /// trial with a Verilog design keeps these too, though it records no
    /// outputs here. An image of the circuit's nonlinear state does hold them:
    /// a line search returns to it and goes on with the same solve.
    rate_limited: crate::xspice::RateLimitIterates,
}

impl XspiceOutputIterates {
    /// Forget both iterates, because the candidate they belong to is over.
    pub(crate) fn clear(&mut self) {
        self.forget_outputs();
        self.rate_limited.clear();
    }

    fn forget_outputs(&mut self) {
        self.current.clear();
        self.previous.clear();
        self.have_current = false;
        self.have_previous = false;
    }

    /// Where the rate-limited outputs stand, for an image of the circuit.
    pub(crate) fn rate_limits(&self) -> &crate::xspice::RateLimitRecords {
        self.rate_limited.records()
    }

    /// Return to an image of the circuit. It holds no outputs.
    pub(crate) fn roll_back(&mut self, rate_limits: crate::xspice::RateLimitRecords) {
        self.forget_outputs();
        self.rate_limited.roll_back(rate_limits);
    }

    /// Whether every recorded output moved less than `criteria` allows
    /// between the last two iterates.
    ///
    /// The tolerance is ngspice's code-model rule, `MIFconvTest` in
    /// `src/xspice/mif/mifconvt.c`: `reltol * max(|new|, |old|) + abstol`.
    /// The absolute floor is the voltage tolerance rather than ngspice's
    /// `CKTabstol`, because ngspice tests only the state variables a model
    /// registers through `cm_analog_converge` while this tests every driven
    /// port, and a port near zero needs a floor in the units it is stamped in.
    ///
    /// The first iterate at a candidate has nothing to be measured against and
    /// contributes no veto: nothing has moved yet, and vetoing it would spend
    /// one extra Newton iteration at every timepoint of every deck that holds
    /// a code model.
    fn converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if !self.have_previous {
            return true;
        }
        let reltol = criteria.relative_tolerance();
        let abstol = criteria.voltage_tolerance();
        // A vector output whose width changed between iterates has not settled
        // by any reading of it.
        self.current.len() == self.previous.len()
            && self
                .current
                .iter()
                .zip(&self.previous)
                .all(|(&current, &previous)| {
                    (current - previous).abs()
                        <= reltol * current.abs().max(previous.abs()) + abstol
                })
    }
}

/// Accepted Verilog-A state carried between circuits rebuilt for adjacent DC
/// sweep points.
///
/// The checkpoint payloads contain only accepted operator/event history.  The
/// accompanying keys deliberately use semantic terminal names rather than
/// raw node IDs, and omit numeric parameter values, so an otherwise identical
/// circuit rebuilt after a TEMP or parameter substitution can continue the
/// same public DC analysis.  Restore validates the complete key set before it
/// applies any payload, so changed topology, model provenance, or instance
/// cardinality fails closed.
#[derive(Debug, Clone, Default)]
pub(crate) struct VerilogADcAcceptedStateCarrier {
    #[cfg(feature = "veriloga")]
    runtime: Vec<RuntimeVerilogADcAcceptedState>,
    #[cfg(feature = "veriloga-builtins-base")]
    generated: Vec<GeneratedVerilogADcAcceptedState>,
    /// The held equilibrium of the mixed modules, installed after the rebuilt
    /// circuit starts digital execution rather than with the analog state.
    #[cfg(feature = "veriloga")]
    mixed: Option<super::mixed_signal::MixedEquilibriumImage>,
}

#[cfg(feature = "veriloga")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RuntimeVerilogADcStateKey {
    instance_name: String,
    model_name: String,
    source_digest: String,
    terminals: Vec<String>,
}

#[cfg(feature = "veriloga")]
#[derive(Debug, Clone)]
struct RuntimeVerilogADcAcceptedState {
    key: RuntimeVerilogADcStateKey,
    checkpoint: crate::device::veriloga::VerilogADeviceCheckpoint,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GeneratedVerilogADcStateKey {
    instance_name: String,
    model_name: String,
    model_identity: String,
    terminals: Vec<String>,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone)]
struct GeneratedVerilogADcAcceptedState {
    key: GeneratedVerilogADcStateKey,
    checkpoint: crate::device::veriloga_builtins::GeneratedVerilogAInstanceCheckpoint,
}

/// Execute every XSPICE event due at or before `time` and fold the result into
/// the resolved event-node values.
///
/// Ordering, supersession and settling belong to the scheduler kernel; what
/// happens here is what an executed event *means* to the analog side: it
/// updates one driver, and the node's value is whatever its drivers resolve
/// to. `Ok(true)` means something an instance can see changed.
///
/// The queue and the value maps arrive as their shared handles rather than as
/// mutable borrows of their contents, and the emptiness check runs before
/// either is unshared. That ordering is the whole point: this is the only
/// writer of the six maps and it runs at every settle pass of every Newton
/// iteration, so taking the mutable view first would copy the event world for
/// every quiet analog step and defeat the sharing the rollback snapshot
/// depends on.
#[cfg(test)]
fn apply_xspice_events_at_or_before(
    event_values: &mut crate::xspice::SharedXspiceEventValues,
    event_queue: &mut crate::xspice::SharedXspiceEventQueue,
    touched_digital_nodes: &mut Vec<NodeId>,
    touched_real_nodes: &mut Vec<NodeId>,
    time: Value,
) -> crate::xspice::CmResult<bool> {
    let mut drained_at = Value::NEG_INFINITY;
    apply_xspice_events_with_resolver(
        event_values,
        event_queue,
        touched_digital_nodes,
        touched_real_nodes,
        time,
        &mut LocalDigitalResolver,
        &mut drained_at,
    )
}

/// An event drain publishes original drivers through the owner of a shared net.
/// Local XSPICE nets retain their ordinary resolver. Returned values are input
/// observations only; the circuit never feeds them back as output contributions.
pub(super) trait XspiceDigitalResolver {
    fn owns(&self, node: NodeId) -> bool;
    fn owns_real(&self, node: NodeId) -> bool;
    fn publish(
        &mut self,
        drivers: &[(
            crate::xspice::event_scheduler::EventTarget,
            crate::xspice::DigitalValue,
        )],
        real_drivers: &[(crate::xspice::event_scheduler::EventTarget, Value)],
        resolved: &mut Vec<(NodeId, crate::xspice::DigitalValue)>,
        resolved_real: &mut Vec<(NodeId, Value)>,
    ) -> crate::xspice::CmResult<()>;
    /// What a converter on an HDL port converts on the shared node `node`,
    /// at its strength levels: the design's drive with every XSPICE driver of
    /// the net but the inserted converters'. The owner's answer while it runs
    /// a trial, and nothing for a node it does not own.
    #[cfg(feature = "veriloga")]
    fn hdl_drive(&self, _node: NodeId) -> Option<crate::xspice::verilog::store::BitDrive> {
        None
    }
}

struct LocalDigitalResolver;
impl XspiceDigitalResolver for LocalDigitalResolver {
    fn owns(&self, _node: NodeId) -> bool {
        false
    }
    fn owns_real(&self, _node: NodeId) -> bool {
        false
    }
    fn publish(
        &mut self,
        drivers: &[(
            crate::xspice::event_scheduler::EventTarget,
            crate::xspice::DigitalValue,
        )],
        real_drivers: &[(crate::xspice::event_scheduler::EventTarget, Value)],
        _resolved: &mut Vec<(NodeId, crate::xspice::DigitalValue)>,
        _resolved_real: &mut Vec<(NodeId, Value)>,
    ) -> crate::xspice::CmResult<()> {
        debug_assert!(drivers.is_empty());
        debug_assert!(real_drivers.is_empty());
        Ok(())
    }
}

// Resolve each physical publication separately. A coarse analog interval may
// contain several queued instants; folding all of them into one driver bank
// would erase intermediate waveform values before they can be recorded.
// `drained_at` is raised to the latest instant an event was drained at.
fn apply_xspice_events_with_resolver(
    event_values: &mut crate::xspice::SharedXspiceEventValues,
    event_queue: &mut crate::xspice::SharedXspiceEventQueue,
    touched_digital_nodes: &mut Vec<NodeId>,
    touched_real_nodes: &mut Vec<NodeId>,
    time: Value,
    resolver: &mut impl XspiceDigitalResolver,
    drained_at: &mut Value,
) -> crate::xspice::CmResult<bool> {
    let Some(first) = event_queue.next_event_time().filter(|next| *next <= time) else {
        touched_digital_nodes.clear();
        touched_real_nodes.clear();
        return Ok(false);
    };
    *drained_at = drained_at.max(first);
    let mut changed = apply_xspice_event_slot(
        event_values,
        event_queue,
        touched_digital_nodes,
        touched_real_nodes,
        time,
        first,
        resolver,
    )?;
    let mut digital = Vec::new();
    let mut real = Vec::new();
    while let Some(next) = event_queue.next_event_time().filter(|next| *next <= time) {
        *drained_at = drained_at.max(next);
        let outcome = apply_xspice_event_slot(
            event_values,
            event_queue,
            &mut digital,
            &mut real,
            time,
            next,
            resolver,
        );
        touched_digital_nodes.append(&mut digital);
        touched_real_nodes.append(&mut real);
        changed |= outcome?;
    }
    touched_digital_nodes.sort_unstable();
    touched_digital_nodes.dedup();
    touched_real_nodes.sort_unstable();
    touched_real_nodes.dedup();
    Ok(changed)
}

fn apply_xspice_event_slot(
    event_values: &mut crate::xspice::SharedXspiceEventValues,
    event_queue: &mut crate::xspice::SharedXspiceEventQueue,
    touched_digital_nodes: &mut Vec<NodeId>,
    touched_real_nodes: &mut Vec<NodeId>,
    bound: Value,
    time: Value,
    resolver: &mut impl XspiceDigitalResolver,
) -> crate::xspice::CmResult<bool> {
    let mut changed = false;
    touched_digital_nodes.clear();
    touched_real_nodes.clear();
    // Shared borrow: nothing is copied for a step with no due event, which is
    // every Newton iteration after the first and every purely analog step.
    if !event_queue.has_event_at_or_before(time) {
        return Ok(false);
    }
    let event_queue = event_queue.make_mut();
    let crate::xspice::XspiceEventValues {
        traces,
        digital_values,
        digital_drivers,
        digital_event_times,
        real_values,
        real_drivers,
        real_event_times,
    } = event_values.make_mut();
    let mut shared_drivers = Vec::new();
    let mut shared_real_drivers = Vec::new();
    event_queue
        .run_due_event_slot(bound, time, |event| {
            let node_id = event.node_id;
            let event_time = event.time;
            let driver_key = (event.instance, event.port_name, event.driver_index);
            match event.value {
                crate::xspice::EventValue::Digital(value) => {
                    if resolver.owns(node_id) {
                        shared_drivers.push((
                            crate::xspice::event_scheduler::EventTarget {
                                node_id,
                                instance: driver_key.0.clone(),
                                port_name: driver_key.1.clone(),
                                driver_index: driver_key.2,
                            },
                            value,
                        ));
                    }
                    digital_drivers
                        .entry(node_id)
                        .or_default()
                        .insert(driver_key, value);
                    let previous_time = digital_event_times.insert(node_id, event_time);
                    changed |= previous_time != Some(event_time);
                    touched_digital_nodes.push(node_id);
                }
                crate::xspice::EventValue::Real(value) => {
                    if resolver.owns_real(node_id) {
                        shared_real_drivers.push((
                            crate::xspice::event_scheduler::EventTarget {
                                node_id,
                                instance: driver_key.0.clone(),
                                port_name: driver_key.1.clone(),
                                driver_index: driver_key.2,
                            },
                            value,
                        ));
                    }
                    real_drivers
                        .entry(node_id)
                        .or_default()
                        .insert(driver_key, value);
                    let previous_time = real_event_times.insert(node_id, event_time);
                    changed |= previous_time != Some(event_time);
                    touched_real_nodes.push(node_id);
                }
            }
        })
        // Named by the instant whose events would not settle: `bound` reaches
        // past the timepoint by the window its models count as now.
        .map_err(|error| {
            crate::xspice::CmError::EvaluationError(xspice_event_settling_message(
                time, &error, false,
            ))
        })?;
    if touched_digital_nodes.len() > 1 {
        touched_digital_nodes.sort_unstable();
        touched_digital_nodes.dedup();
    }
    if touched_real_nodes.len() > 1 {
        touched_real_nodes.sort_unstable();
        touched_real_nodes.dedup();
    }
    for &node_id in touched_digital_nodes.iter() {
        if resolver.owns(node_id) {
            continue;
        }
        let resolved = digital_drivers
            .get(&node_id)
            .and_then(|drivers| {
                let mut values = drivers.values();
                let first = *values.next()?;
                Some(values.fold(first, |resolved, value| resolved.resolve(value)))
            })
            .unwrap_or_default();
        let previous_value = digital_values.insert(node_id, resolved);
        changed |= previous_value != Some(resolved);
        if previous_value != Some(resolved) {
            traces.record(time, node_id, crate::xspice::EventValue::Digital(resolved));
        }
    }
    if !shared_drivers.is_empty() || !shared_real_drivers.is_empty() {
        let mut resolved = Vec::new();
        let mut resolved_real = Vec::new();
        resolver.publish(
            &shared_drivers,
            &shared_real_drivers,
            &mut resolved,
            &mut resolved_real,
        )?;
        for (node, value) in resolved {
            changed |= digital_values.insert(node, value) != Some(value);
        }
        for (node, value) in resolved_real {
            changed |= real_values.insert(node, value).map(f64::to_bits) != Some(value.to_bits());
        }
    }
    for &node_id in touched_real_nodes.iter() {
        if resolver.owns_real(node_id) {
            continue;
        }
        let resolved = real_drivers
            .get(&node_id)
            .map(|drivers| drivers.values().copied().sum())
            .unwrap_or(0.0);
        let previous_value = real_values.insert(node_id, resolved);
        changed |= previous_value != Some(resolved);
        if previous_value != Some(resolved) {
            traces.record(time, node_id, crate::xspice::EventValue::Real(resolved));
        }
    }
    Ok(changed)
}

/// Mark the fan-out of both touched-node lists as having dirty event inputs.
///
/// Every drain is followed by this, the failing ones included: `run_due_events`
/// can report an oscillation after it has already executed events, and the
/// nodes those events moved are in the lists whether or not the call returned
/// `Ok`.
fn mark_drained_fanout_dirty(
    dispatch: &super::xspice_dispatch::XspiceEventDispatch,
    instances: &mut XspiceInstances,
    touched_digital_nodes: &[NodeId],
    touched_real_nodes: &[NodeId],
) {
    dispatch.mark_fanout_dirty(instances, EventInputKind::Digital, touched_digital_nodes);
    dispatch.mark_fanout_dirty(instances, EventInputKind::Real, touched_real_nodes);
}

/// Register each event connection's value domain. Analog connections retain
/// their electrical meaning; the auto-bridge planner handles domain boundaries.
fn mark_xspice_event_connection_nets(
    kinds: &mut NetKinds,
    connection: &crate::xspice::PortConnection,
) {
    for node in connection.digital_nodes() {
        kinds.register(node, NetKind::Digital);
    }
    for node in connection.real_nodes() {
        kinds.register(node, NetKind::Real);
    }
}

#[inline]
fn set_projected_node(
    solution: &mut [Value],
    node: usize,
    value: Value,
    rollback: &mut Vec<(usize, Value)>,
) {
    if node > 0
        && let Some(slot) = solution.get_mut(node - 1)
        && *slot != value
    {
        rollback.push((node - 1, *slot));
        *slot = value;
    }
}

#[inline]
fn projected_node_value(solution: &[Value], node: usize) -> Option<Value> {
    if node == 0 {
        Some(0.0)
    } else {
        solution.get(node - 1).copied()
    }
}

/// Write one ideal voltage output `value` across `pos` and `neg` of the
/// candidate solution, recording each overwritten entry in `rollback`.
///
/// A grounded output sets its node. A floating pair takes half the
/// correction on each node, which keeps the pair's common mode where the
/// solve put it. That split need not realize `value` exactly in floating
/// point: when the corrected difference lands on a rounding tie, both nodes
/// move by one unit in the last place, the rounded difference lands just as
/// far from `value` on the other side, and the next projection moves them
/// back. A coupled acceptance re-projects until nothing moves, so it would
/// never settle. The pair is therefore written only when the move brings its
/// rounded difference strictly closer to `value`, which makes projecting an
/// already projected pair a no-op.
#[inline]
fn project_voltage_pair(
    solution: &mut [Value],
    pos: usize,
    neg: usize,
    value: Value,
    rollback: &mut Vec<(usize, Value)>,
) {
    if !value.is_finite() {
        return;
    }
    match (pos, neg) {
        (0, 0) => {}
        (node, 0) => set_projected_node(solution, node, value, rollback),
        (0, node) => set_projected_node(solution, node, -value, rollback),
        (pos, neg) => {
            let Some(pos_value) = projected_node_value(solution, pos) else {
                return;
            };
            let Some(neg_value) = projected_node_value(solution, neg) else {
                return;
            };
            let correction = value - (pos_value - neg_value);
            let next_pos = pos_value + 0.5 * correction;
            let next_neg = neg_value - 0.5 * correction;
            if correction.is_finite() && (value - (next_pos - next_neg)).abs() >= correction.abs() {
                return;
            }
            set_projected_node(solution, pos, next_pos, rollback);
            set_projected_node(solution, neg, next_neg, rollback);
        }
    }
}

/// Render a scheduler settling failure as the analysis-level diagnostic.
///
/// The old bounded relaxation could only say which nodes were still changing
/// when it gave up. The scheduler counts activations per driver, so what comes
/// out names the instances and ports that would not quiet, busiest first,
/// which is what identifies a zero-delay loop.
///
/// `optioned` says the pass bound is `.options maxevtiter`'s rather than the
/// circuit's own.
fn xspice_event_settling_message(
    time: Value,
    error: &crate::xspice::event_scheduler::SchedulerError,
    optioned: bool,
) -> String {
    use crate::xspice::event_scheduler::{OscillationCause, SchedulerError};

    let SchedulerError::Oscillation(diagnostic) = error else {
        return format!("event scheduling failed at time {time:e}: {error}");
    };
    let ceiling = match diagnostic.cause {
        // ngspice's `max_event_passes`.
        OscillationCause::DeltaCycleLimit if optioned => format!(
            "{} (.options maxevtiter)",
            counted(u64::from(diagnostic.delta_cycle_limit), "pass", "passes")
        ),
        OscillationCause::DeltaCycleLimit => format!(
            "{} passes (its event outputs and one more, which a network \
             without a loop settles within)",
            diagnostic.delta_cycle_limit
        ),
        OscillationCause::EventLimit => format!("{} events", diagnostic.event_limit),
        OscillationCause::RepeatedState { period } => format!(
            "{} delta cycles (its state repeats every {period})",
            diagnostic.delta_cycles
        ),
    };
    let drivers: Vec<String> = diagnostic
        .entities
        .iter()
        .map(|(target, count)| {
            format!(
                "{}.{} fired {count} times",
                target.instance, target.port_name
            )
        })
        .collect();
    let busiest = if drivers.is_empty() {
        "no driver fired".to_string()
    } else {
        drivers.join(", ")
    };
    format!(
        "event network did not settle at time {time:e} within {ceiling} \
         after {} and {} ({busiest})",
        counted(u64::from(diagnostic.delta_cycles), "pass", "passes"),
        counted(diagnostic.events_executed, "event", "events"),
    )
}

/// `count` and the noun for it.
fn counted(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// How a code model's reactive contribution is turned into a companion stamp:
/// the integration coefficients for the step, and whether Xyce's second-order
/// one-step start-up applies to them. The flag selects which of the
/// coefficients are read, so neither means anything without the other.
#[derive(Clone, Copy)]
pub(crate) struct XspiceCompanionPolicy<'a> {
    pub coefficients: &'a crate::numerics::integration::CompanionCoefficients,
    pub xyce_one_step_order2: bool,
}

#[cfg(feature = "veriloga")]
impl XspiceCompanionPolicy<'_> {
    /// The common analog companion contract for runtime and mixed HDL models.
    pub(crate) fn veriloga_rules(
        self,
        dt: Value,
    ) -> Result<rspice_veriloga::vm::IntegrationRules, String> {
        // OneStep2 assembles (Q-Qprev)/dt + (F+Fprev)/2. Its ddt
        // stamp is doubled BE before the external half-weight; internal
        // integrators and filters instead solve their full trapezoidal rule.
        let coefficients = if self.xyce_one_step_order2 {
            crate::numerics::integration::CompanionCoefficients::backward_euler()
        } else {
            *self.coefficients
        };
        let derivative: rspice_veriloga::vm::IntegrationCoefficients =
            rspice_veriloga_runtime::GeneratedDdtCoefficients::from_companion_values_with_derivative_scale(
                coefficients.coeff_g, coefficients.coeff_v_n,
                coefficients.coeff_v_n_minus_1, coefficients.needs_two_history,
                coefficients.coeff_i_n, dt,
            ).map_err(|error| error.to_string())?
                .scaled(if self.xyce_one_step_order2 { 2.0 } else { 1.0 }).into();
        let state = if self.xyce_one_step_order2 && derivative.active {
            rspice_veriloga::vm::IntegrationCoefficients {
                previous_derivative_scale: 1.0,
                ..derivative
            }
        } else {
            derivative
        };
        rspice_veriloga::vm::IntegrationRules::new(derivative, state)
            .map_err(|error| error.to_string())
    }
}

impl CircuitData {
    /// Authenticate the event image against actual elaborated producers and a
    /// restored shared owner, before the circuit installs either component.
    pub(crate) fn xspice_event_checkpoint_topology(
        &self,
        #[cfg(feature = "veriloga")] coordinator: Option<
            &crate::xspice::verilog::MixedDigitalCoordinator,
        >,
    ) -> Result<crate::xspice::event_checkpoint::EventCheckpointTopology, String> {
        let mut drivers = Vec::new();
        for instance in &self.xspice_instances {
            instance.for_each_digital_output_driver(|target| drivers.push((target, false)));
            instance.for_each_real_output_driver(|target| drivers.push((target, true)));
        }
        #[cfg(not(feature = "veriloga"))]
        let (shared, external) = ([], []);
        #[cfg(feature = "veriloga")]
        let shared = match (&self.scheduler.mixed_xspice_bindings, coordinator) {
            (Some(bindings), Some(owner)) => bindings.checkpoint_observations(owner)?,
            (Some(_), None) => {
                return Err("shared code-model checkpoint has no restored HDL owner".into());
            }
            (None, _) => Vec::new(),
        };
        #[cfg(feature = "veriloga")]
        let external = coordinator
            .into_iter()
            .flat_map(|owner| owner.external_contributions())
            .map(|(target, value)| (target.clone(), value));
        let mut topology = crate::xspice::event_checkpoint::EventCheckpointTopology::new(
            drivers, shared, external,
        )?;
        // Match the accepted wave's drain horizon. An uncoupled model can
        // see an event up to one coincidence window ahead of analog time.
        if self.has_xspice_event_driven_devices() && !self.has_coupled_event_nets() {
            topology.coincidence = self.xspice_code_model_coincidence;
        }
        Ok(topology)
    }

    //=========================================================================
    // XSPICE Code Model Interface
    //=========================================================================

    /// Check if circuit has any XSPICE code model instances
    #[inline]
    pub fn has_xspice_devices(&self) -> bool {
        !self.xspice_instances.is_empty()
    }

    pub(crate) fn has_coupled_event_nets(&self) -> bool {
        self.scheduler.has_coupled_event_nets()
    }

    /// Coupled event nets are evaluated with the mixed circuit trial.
    pub(crate) fn has_independent_xspice_evaluation(&self) -> bool {
        self.has_xspice_devices() && !self.has_coupled_event_nets()
    }

    /// Add an XSPICE code model instance and update derived circuit metadata.
    pub(crate) fn add_xspice_instance(&mut self, instance: XspiceInstance) {
        self.xspice_has_event_driven_devices |= instance
            .ports()
            .iter()
            .any(|port| port.default_type.is_event_driven());
        instance.for_each_event_load_contribution(|node, load| {
            self.xspice_event_loads.add(node, load);
        });
        for connection in instance.connections() {
            mark_xspice_event_connection_nets(&mut self.net_kinds, connection);
        }
        self.xspice_instances
            .push(crate::xspice::SharedXspiceInstance::new(instance));
        self.invalidate_xspice_event_dispatch();
    }

    /// Separate a constructed connect module's event endpoint from its physical
    /// node before simulation starts. Rebuild every derived connection index.
    #[cfg(feature = "veriloga")]
    pub(crate) fn rebind_xspice_event_node(&mut self, from: usize, to: usize) {
        self.xspice_event_loads.clear();
        for instance in &mut self.xspice_instances {
            instance.make_mut().rebind_event_node(from, to);
            instance.for_each_event_load_contribution(|node, load| {
                self.xspice_event_loads.add(node, load);
            });
        }
        self.rebuild_net_kinds();
        self.invalidate_xspice_event_dispatch();
    }

    /// Check if any XSPICE instance participates in event-driven scheduling.
    #[inline]
    pub fn has_xspice_event_driven_devices(&self) -> bool {
        self.xspice_has_event_driven_devices
    }

    /// Whether the analog solution can be stepped by a digital edge rather
    /// than by an independent source.
    ///
    /// An event-driven code model does that through its D/A outputs, a
    /// Verilog-AMS port's converter among them, and a mixed Verilog-AMS host
    /// does it through a discrete value its analog block reads: at a scheduled
    /// edge the drive moves discontinuously, and `max_expected_source_delta` —
    /// which sees only the analog independent sources — predicts none of it.
    /// Any recovery guard that reasons "the sources are quiet, so a large
    /// solution move is nonphysical" must therefore be disarmed for both, not
    /// just for XSPICE.
    #[inline]
    pub(crate) fn has_event_driven_boundaries(&self) -> bool {
        if self.has_xspice_event_driven_devices() {
            return true;
        }
        #[cfg(feature = "veriloga")]
        {
            self.has_mixed_signal_hosts()
        }
        #[cfg(not(feature = "veriloga"))]
        {
            false
        }
    }

    /// Rebuild event kinds from the already-rebound XSPICE connections and
    /// circuit HDL graph. Ground has no event kind.
    #[cfg(feature = "veriloga")]
    pub(crate) fn rebuild_net_kinds(&mut self) {
        self.net_kinds = NetKinds::default();
        for instance in &self.xspice_instances {
            for connection in instance.connections() {
                mark_xspice_event_connection_nets(&mut self.net_kinds, connection);
            }
        }
        if let Some(digital) = &self.scheduler.mixed_digital_coordinator {
            for (node, real) in digital.event_domains() {
                self.net_kinds.register(
                    node,
                    if real {
                        NetKind::Real
                    } else {
                        NetKind::Digital
                    },
                );
            }
        }
        // Rebound connections move the nets the sensitivity map is keyed by,
        // so it is rebuilt from the same replay this cache is.
        self.invalidate_xspice_event_dispatch();
    }

    /// Whether a node identity has an event-value representation. Its
    /// electrical equations, when present, still belong to the analog solver.
    /// Ground and unknown nodes have no registered event representation.
    #[inline]
    pub(crate) fn is_discrete_net(&self, node: NodeId) -> bool {
        self.net_kinds.kind(node).is_discrete()
    }

    /// Zero-based MNA rows that also serve as event-node identities.
    pub(crate) fn xspice_event_node_matrix_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.net_kinds.discrete_nodes().map(|node| node - 1)
    }

    /// Which event domain owns a node identity outright: an event kind is
    /// registered for it and no analog stamp reaches it.
    ///
    /// This is the one predicate the analog result namespace is built from. An
    /// event-only net owns an MNA placeholder row that the assembly closes
    /// with the identity equation `v = 0`; that row is a rank repair, not a
    /// solved level, so publishing it as `V(net)` publishes 0 V for a net that
    /// carries events. The kind comes back with the answer because the refusal
    /// has to name the carrier that does exist, and the two domains publish
    /// under different spellings.
    ///
    /// [`Self::is_discrete_net`] alone is not the predicate. An auto-bridged
    /// node carries a digital identity *and* a bridge that conducts on it, so
    /// it keeps `V()` and `D()` both — the same hybrid ngspice publishes on
    /// both sides.
    #[inline]
    pub fn event_only_net_kind(&self, node: NodeId) -> Option<EventOnlyNetKind> {
        if self
            .analog_touched_nodes
            .as_ref()
            .is_none_or(|touched| touched.get(node).copied().unwrap_or(false))
        {
            return None;
        }
        match self.net_kinds.kind(node) {
            NetKind::Continuous => None,
            NetKind::Digital | NetKind::DigitalAndReal => Some(EventOnlyNetKind::Digital),
            NetKind::Real => Some(EventOnlyNetKind::Real),
        }
    }

    /// The deck nets a mixed module's boundary bits and real values are
    /// recorded on.
    ///
    /// A converted boundary net keeps its voltage and also carries the bit
    /// or real value the module drove or read there, so the run publishes an
    /// event trace under the net's own name although the net is not
    /// event-only. These
    /// are the nets that are digital without being [event-only], and the
    /// event-net selection has to know them to be able to name them.
    ///
    /// [event-only]: Self::event_only_net_kind
    pub(crate) fn mixed_boundary_trace_nodes(&self) -> std::collections::BTreeSet<NodeId> {
        #[cfg(feature = "veriloga")]
        {
            let mut nodes = std::collections::BTreeSet::new();
            for host in &self.mixed_signal_hosts {
                host.boundary_trace_bindings(|node, _, _, _| {
                    if node > 0 {
                        nodes.insert(node);
                    }
                });
                host.real_boundary_trace_bindings(|node, _endpoint, _| {
                    nodes.insert(node);
                });
            }
            nodes
        }
        #[cfg(not(feature = "veriloga"))]
        std::collections::BTreeSet::new()
    }

    /// The private event endpoints a converted boundary bit was moved to.
    ///
    /// Elaboration gives a port bit that meets an analog net its own event
    /// node (`X1.A__EVENT_0`) for the converter to drive or read, and the
    /// deck net records the same bit under the author's name
    /// ([`Self::mixed_boundary_trace_nodes`]), so the endpoint is a second
    /// copy. Not when several converted bits share one deck net: each
    /// endpoint is then the only record of its own driver. Nor when a
    /// declared bus names it: an inout bit or tied vector bits have no deck
    /// spelling of their own.
    pub(crate) fn mixed_converter_event_endpoints(&self) -> std::collections::BTreeSet<NodeId> {
        #[cfg(feature = "veriloga")]
        {
            let mut by_deck_net: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
            for host in &self.mixed_signal_hosts {
                host.converter_event_endpoints(|deck, endpoint| {
                    by_deck_net.entry(deck).or_default().push(endpoint);
                });
            }
            let mut nodes: std::collections::BTreeSet<NodeId> = by_deck_net
                .into_values()
                .filter_map(|endpoints| match endpoints[..] {
                    [only] => Some(only),
                    _ => None,
                })
                .collect();
            for bus in self
                .mixed_signal_hosts
                .iter()
                .flat_map(|host| host.boundary_buses())
            {
                for node in &bus.members {
                    nodes.remove(node);
                }
            }
            nodes
        }
        #[cfg(not(feature = "veriloga"))]
        std::collections::BTreeSet::new()
    }

    /// Record the analog-touch classification the netlist build computed.
    ///
    /// One producer, one answer: the mixed-boundary classifier and the result
    /// namespace ask the same question of the same set, so a pure-XSPICE deck
    /// in a build without the `veriloga` feature gets the classification too.
    pub(crate) fn set_analog_touched_nodes(&mut self, nodes: &std::collections::BTreeSet<NodeId>) {
        let highest = nodes.iter().next_back().copied().unwrap_or(0);
        let mut touched = vec![false; self.num_nodes.max(highest) + 1];
        for &node in nodes {
            touched[node] = true;
        }
        self.analog_touched_nodes = Some(touched);
    }

    /// Mark the run as a segment continued from a captured image over a
    /// locked mesh, or not, on every XSPICE instance that is not marked so
    /// already.
    pub(crate) fn set_xspice_segment_from_image(&mut self, segment: bool) {
        for instance in &mut self.xspice_instances {
            if instance.segment_from_image() != segment {
                instance.make_mut().set_segment_from_image(segment);
            }
        }
    }

    /// Set transient run context on all XSPICE instances.
    pub(crate) fn set_xspice_transient_context(&mut self, tstep: Value, tstop: Value) {
        let tstep = (tstep.is_finite() && tstep > 0.0).then_some(tstep);
        let tstop = (tstop.is_finite() && tstop >= 0.0).then_some(tstop);
        for instance in &mut self.xspice_instances {
            instance.make_mut().set_transient_run_context(tstep, tstop);
        }
    }

    #[cfg(feature = "veriloga")]
    #[inline]
    pub fn has_veriloga_devices(&self) -> bool {
        !self.veriloga_devices.is_empty()
    }

    #[cfg(feature = "veriloga")]
    pub fn add_veriloga_device(&mut self, mut device: crate::device::veriloga::VerilogADevice) {
        device.set_simulation_parameters(self.generated_simulation_parameters);
        // The first load of each named limiter is the initial-junction load,
        // whichever solve makes it.
        device.begin_initial_junction_limiting();
        self.record_node_tolerances(device.bound_node_tolerances());
        self.non_electrical_state_nodes
            .extend(device.non_electrical_node_indices());
        self.veriloga_devices.add(device);
    }

    /// Continuation settings belong to the solver and survive device rollback.
    #[cfg(feature = "veriloga")]
    pub(crate) fn sync_veriloga_simulation_parameters(&mut self) {
        for device in self.veriloga_devices.iter_mut() {
            device.set_simulation_parameters(self.generated_simulation_parameters);
        }
        for host in &mut self.mixed_signal_hosts {
            host.set_simulation_parameters(self.generated_simulation_parameters);
        }
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn veriloga_devices(&self) -> &crate::device::veriloga::VerilogADevices {
        &self.veriloga_devices
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn veriloga_devices_mut(&mut self) -> &mut crate::device::veriloga::VerilogADevices {
        &mut self.veriloga_devices
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[inline]
    pub fn has_generated_veriloga_devices(&self) -> bool {
        !self.generated_veriloga_devices.is_empty()
    }

    #[inline]
    pub(crate) fn has_any_veriloga_devices(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if !self.veriloga_devices.is_empty() || !self.mixed_signal_hosts.is_empty() {
            return true;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if !self.generated_veriloga_devices.is_empty() {
            return true;
        }
        false
    }

    /// Whether some Verilog-A instance, loaded from its `.va` source or
    /// generated from it, makes no `$limit` call, so that the operating-point
    /// Newton line-searches its step (`line_search_veriloga_step`).
    ///
    /// A model that limits its own junctions (VBIC's `$limit(..., "pnjlim",
    /// ...)`) anchors each iterate at the one before, as a SPICE device does,
    /// and keeps the full step. One that limits nothing has only the solver to
    /// keep a step inside its domain. Both routes of one model answer alike.
    /// Mixed-signal hosts are not compact models and keep the full step.
    pub(crate) fn has_veriloga_instance_without_limiting(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_devices
            .iter()
            .any(|device| !device.limits_newton_steps())
        {
            return true;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if self
            .generated_veriloga_devices
            .iter()
            .any(|device| !device.limits_newton_steps())
        {
            return true;
        }
        false
    }

    /// Whether some Verilog-A device's `@(final_step)` body can change its
    /// equations at the stop time, where the event runs
    /// (`VerilogADevice::final_step_feeds_equations`). A build-time generated
    /// compact model is not asked: no shipped one has a body that feeds a
    /// contribution, which `generated_builtin_final_step_bodies_feed_no_equations`
    /// checks, so both routes solve its stop time alike.
    pub(crate) fn veriloga_final_step_feeds_equations(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices
                .iter()
                .any(|device| device.final_step_feeds_equations())
                || self
                    .mixed_signal_hosts
                    .iter()
                    .any(|host| host.analog_final_step_feeds_equations())
        }
        #[cfg(not(feature = "veriloga"))]
        false
    }

    /// Smallest interval supported by every installed Verilog-A execution path.
    #[inline]
    pub(crate) fn veriloga_integration_timestep_floor(&self) -> Value {
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        if self.has_any_veriloga_devices() {
            return rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR;
        }
        0.0
    }

    /// Whether any model supplies its own initial equilibrium nodeset.
    pub(crate) fn veriloga_requires_nodeset_phase(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_devices
            .iter()
            .any(|device| device.requires_nodeset_phase())
            || self
                .mixed_signal_hosts
                .iter()
                .any(|host| host.requires_nodeset_phase())
        {
            return true;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if self.generated_veriloga_devices.requires_nodeset_phase() {
            return true;
        }
        false
    }

    /// Whether every Verilog-A instance can participate in Xyce OneStep's
    /// order-two F/Q split without changing its model equations.
    ///
    /// Runtime and mixed models carry the full-source equation proof and use
    /// distinct derivative/internal-state companions. Generated models retain
    /// their own compiler-proven capability, including their IDT restriction.
    /// An unqualified model selects ordinary trapezoidal/Gear companions.
    pub(crate) fn veriloga_one_step_dae_split_safe(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_devices
            .iter()
            .any(|device| !device.one_step_dae_split_safe())
            || self
                .mixed_signal_hosts
                .iter()
                .any(|host| !host.one_step_dae_split_safe())
        {
            return false;
        }

        #[cfg(feature = "veriloga-builtins-base")]
        if !self
            .generated_veriloga_devices
            .all_one_step_dae_split_safe()
        {
            return false;
        }

        true
    }

    #[cfg(feature = "veriloga-builtins-base")]
    pub fn add_generated_veriloga_device(
        &mut self,
        device: crate::device::veriloga_builtins::BuiltinVerilogAInstance,
    ) {
        self.non_electrical_state_nodes
            .extend(device.non_electrical_node_indices());
        for (node, units) in device.non_voltage_terminals() {
            self.record_potential_units(node, units);
        }
        self.record_node_tolerances(device.bound_node_tolerances());
        self.generated_veriloga_devices.add(device);
    }

    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn generated_veriloga_devices(
        &self,
    ) -> &crate::device::veriloga_builtins::BuiltinVerilogADevices {
        &self.generated_veriloga_devices
    }

    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn generated_veriloga_devices_mut(
        &mut self,
    ) -> &mut crate::device::veriloga_builtins::BuiltinVerilogADevices {
        &mut self.generated_veriloga_devices
    }

    /// Log one XSPICE evaluation failure, naming the iterate it happened at,
    /// and not again while the same failure repeats.
    ///
    /// What this is NOT is a decision to tolerate the failure. A code model
    /// that returns a `CmError` is latched into
    /// [`Self::xspice_evaluation_error`] by the evaluation itself, deliberately
    /// outside the trial image, and
    /// [`Self::take_xspice_evaluation_error`] turns that latch into a
    /// run-ending `Circuit` at the next accepted timestep, at the end of a DC
    /// solve, and at transient start and end. So the sequence is: warned here
    /// at the iterate that produced it, fatal one acceptance later — never
    /// rejectable, never ignored.
    ///
    /// This function exists for the repetition. The Newton loop evaluates
    /// XSPICE once per iteration and wrote the line every time, so a failing
    /// timepoint produced dozens of identical warnings before the one error
    /// that ends the run. The error text already names the instance
    /// (`"{instance}: {error}"`, the wave stepper); this adds the iterate and
    /// keeps only the first of each distinct line until the analysis moves on
    /// (see [`Self::clear_xspice_evaluation_warning`]).
    fn warn_xspice_evaluation(&mut self, time: Value, error: &crate::xspice::CmError) {
        self.warn_xspice_once(format!(
            "Code-model evaluation error at the trial iterate t={time:.6e} s: {error}"
        ));
    }

    /// Write one XSPICE warning line unless it is the line already written.
    fn warn_xspice_once(&mut self, line: String) {
        if self.xspice_evaluation_warning.as_deref() == Some(line.as_str()) {
            return;
        }
        log::warn!("{line}");
        self.xspice_evaluation_warning = Some(line);
    }

    /// Forget the last warning written, so the next analysis coordinate starts
    /// from silence.
    ///
    /// The de-dup key is the rendered line, and a rendered line is not unique
    /// across an analysis: every point of a DC sweep is at t = 0, a `.STEP` or
    /// Monte-Carlo clone inherits the field with the circuit it was cloned
    /// from, and two accepted timepoints closer than the `{:.6e}` format can
    /// separate render identically. Any of those would suppress a real second
    /// failure. Clearing at each accepted step and at each DC solve bounds the
    /// key to the one place it is meant to work — the Newton iterations of a
    /// single point.
    pub(crate) fn clear_xspice_evaluation_warning(&mut self) {
        self.xspice_evaluation_warning = None;
    }

    /// Evaluate all XSPICE code model instances for the requested analysis type.
    pub fn evaluate_xspice_with_analysis(
        &mut self,
        time: Value,
        timestep: Value,
        voltages: &[Value],
        analysis: crate::xspice::AnalysisType,
    ) {
        if let Err(e) = self.try_evaluate_xspice_with_analysis(time, timestep, voltages, analysis) {
            self.warn_xspice_evaluation(time, &e);
        }
    }

    /// Evaluate all XSPICE code model instances for one Newton load of an
    /// operating-point solve. A transient's operating point evaluates with the
    /// transient's analysis type; the instances are told it is an operating
    /// point all the same, since Xyce runs its DIG devices' DCOP load there
    /// (`dcopFlag`, N_ANP_Transient.C:879).
    pub(crate) fn evaluate_xspice_operating_point_load(
        &mut self,
        time: Value,
        voltages: &[Value],
        analysis: crate::xspice::AnalysisType,
    ) {
        self.xspice_operating_point_load = true;
        self.evaluate_xspice_with_analysis(time, 0.0, voltages, analysis);
        self.xspice_operating_point_load = false;
    }

    /// Fallible XSPICE evaluation for the requested analysis type.
    pub fn try_evaluate_xspice_with_analysis(
        &mut self,
        time: Value,
        timestep: Value,
        solution: &[Value],
        analysis: crate::xspice::AnalysisType,
    ) -> crate::xspice::CmResult<()> {
        self.try_evaluate_xspice_with_analysis_phase(
            time,
            timestep,
            solution,
            analysis,
            crate::xspice::EvaluationPhase::DirectEvaluation,
        )
    }

    fn try_evaluate_xspice_with_analysis_phase(
        &mut self,
        time: Value,
        timestep: Value,
        solution: &[Value],
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
    ) -> crate::xspice::CmResult<()> {
        self.try_evaluate_xspice_with_analysis_phase_and_coefficients(
            time,
            timestep,
            solution,
            analysis,
            phase,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
        )
    }

    fn try_evaluate_xspice_with_analysis_phase_and_coefficients(
        &mut self,
        time: Value,
        timestep: Value,
        solution: &[Value],
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
        companion: XspiceCompanionPolicy<'_>,
    ) -> crate::xspice::CmResult<()> {
        self.try_evaluate_xspice_restored_by(
            time, timestep, solution, analysis, phase, companion, false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn try_evaluate_xspice_restored_by(
        &mut self,
        time: Value,
        timestep: Value,
        solution: &[Value],
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
        companion: XspiceCompanionPolicy<'_>,
        restored_by_caller: bool,
    ) -> crate::xspice::CmResult<()> {
        if self.has_coupled_event_nets() {
            return Err(crate::xspice::CmError::EvaluationError(
                "enrolled code-model drivers require the joint circuit candidate".into(),
            ));
        }
        let mut wave = self.begin_xspice_active_wave(time, timestep, analysis, phase, companion)?;
        wave.restored_by_caller = restored_by_caller;
        while self.step_xspice_active_wave(&mut wave, solution)? {}
        self.record_xspice_output_iterate(time, phase);
        Ok(())
    }

    /// Record this evaluation's code-model outputs as the newest Newton
    /// iterate at `time`.
    ///
    /// This is the only writer of [`XspiceOutputIterates`], and it sits here
    /// rather than at the trial stamp so that the criterion reads the same
    /// operands whatever the analysis: a DC iterate is not rolled back and a
    /// transient probe is, and neither difference is the criterion's business.
    ///
    /// Only the phases that *are* Newton iterates are recorded. An accepted
    /// step's evaluation is the answer, not a candidate for it, and letting it
    /// in would leave the next timepoint's first probe measuring itself
    /// against the previous timepoint.
    fn record_xspice_output_iterate(&mut self, time: Value, phase: crate::xspice::EvaluationPhase) {
        if !matches!(
            phase,
            crate::xspice::EvaluationPhase::DirectEvaluation
                | crate::xspice::EvaluationPhase::RollbackableProbe
        ) {
            return;
        }
        self.ensure_xspice_event_dispatch();
        let iterates = &mut self.xspice_output_iterates;
        if iterates.candidate_time.to_bits() != time.to_bits() {
            iterates.candidate_time = time;
            iterates.previous.clear();
            iterates.have_previous = false;
        } else if iterates.have_current {
            std::mem::swap(&mut iterates.previous, &mut iterates.current);
            iterates.have_previous = true;
        }
        iterates.current.clear();
        // An instance that drives only event ports would append zeros at every
        // iterate, which no tolerance can veto, so only the others are read.
        // Both iterates leave out the same instances, so they still align.
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch");
        for &index in dispatch.continuous_output_instances() {
            self.xspice_instances[index as usize].collect_output_iterate(&mut iterates.current);
        }
        iterates.have_current = true;
    }

    /// Set the window every code model counts as the current instant in the
    /// transient evaluations that follow
    /// ([`crate::numerics::integration::code_model_coincidence`]).
    pub(crate) fn set_code_model_coincidence(&mut self, window: Value) {
        self.xspice_code_model_coincidence = window;
    }

    pub(crate) fn begin_xspice_active_wave(
        &mut self,
        time: Value,
        timestep: Value,
        analysis: crate::xspice::AnalysisType,
        phase: crate::xspice::EvaluationPhase,
        companion: XspiceCompanionPolicy<'_>,
    ) -> crate::xspice::CmResult<XspiceActiveWave> {
        self.ensure_xspice_event_dispatch();
        let count = self.xspice_instances.len();
        self.xspice_dispatch_pending.reset(count);
        self.xspice_dispatch_next_pending.reset(count);
        Ok(XspiceActiveWave {
            time,
            timestep,
            analysis,
            phase,
            coefficients: *companion.coefficients,
            xyce_one_step_order2: companion.xyce_one_step_order2,
            // Only the transient stepper lands steps early; every other
            // analysis evaluates at the instant it names.
            coincidence: if analysis == crate::xspice::AnalysisType::Transient {
                self.xspice_code_model_coincidence
            } else {
                crate::numerics::integration::code_model_coincidence(0.0, 0.0)
            },
            operating_point_load: self.xspice_operating_point_load,
            current_source_values: self.current_sources.values_at_time(time),
            analog_transitions: Default::default(),
            pass: 0,
            defer_mixed_adc: false,
            adcs_released_in: None,
            interpolated: false,
            at_candidate: true,
            analog_feedback: false,
            restored_by_caller: false,
            inputs_from_hdl: false,
            settle_instant: Value::NEG_INFINITY,
        })
    }

    /// Owe an evaluation to every instance reading a voltage from `nodes`.
    ///
    /// The accepted step's voltage projection writes model outputs back into
    /// the solution and then re-settles the boundary. Whatever reads one of
    /// the rows it moved has a stale input and must run again; everything else
    /// would recompute the same answer from the same inputs, and running it
    /// again would execute its accepted-phase side effects a second time.
    #[cfg(feature = "veriloga")]
    pub(crate) fn record_xspice_analog_input_dispatch(&mut self, nodes: &[NodeId]) {
        if nodes.is_empty() {
            return;
        }
        // Whoever opened the wave these marks belong to sized the pending
        // vector from the instance count, and that count is fixed once the
        // circuit is built, so the two agree on every path that reaches here.
        // They have to: a short vector cannot be indexed by instance, and
        // returning instead would accept the candidate with the stale analog
        // inputs the projection just invalidated -- no error, no log, no
        // symptom but a wrong answer. Say it where a debug build can hear it,
        // and keep the release build's harmless refusal to index out of range.
        debug_assert_eq!(
            self.xspice_dispatch_pending.capacity(),
            self.xspice_instances.len(),
            "Code-model analog-input dispatch marks dropped: {} pending slot(s) for {} instance(s)",
            self.xspice_dispatch_pending.capacity(),
            self.xspice_instances.len()
        );
        if self.xspice_dispatch_pending.capacity() != self.xspice_instances.len() {
            return;
        }
        self.ensure_xspice_event_dispatch();
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch");
        dispatch.record_analog_fanout_pending(&mut self.xspice_dispatch_pending, nodes);
    }

    /// Publish an already-resolved shared-net observation bank. These values
    /// are not XSPICE output contributions. Mark both the persistent input
    /// signature and this active wave's pending fanout before resuming it.
    ///
    /// Shared-net observation is the mixed HDL path, so this follows the
    /// `coupled` module that drives it rather than being dead without it.
    #[cfg(feature = "veriloga")]
    pub(crate) fn observe_xspice_shared_digital_inputs(
        &mut self,
        wave: &mut XspiceActiveWave,
        values: &[(NodeId, crate::xspice::DigitalValue)],
    ) {
        wave.inputs_from_hdl |= !values.is_empty();
        self.xspice_touched_digital_nodes.clear();
        for &(node, value) in values {
            if node == 0 {
                continue;
            }
            if self.scheduler.xspice_event_values.digital_values.get(&node) == Some(&value)
                && self
                    .scheduler
                    .xspice_event_values
                    .digital_event_times
                    .get(&node)
                    == Some(&wave.time)
            {
                continue;
            }
            let observed = self.scheduler.xspice_event_values.make_mut();
            observed.digital_values.insert(node, value);
            observed.digital_event_times.insert(node, wave.time);
            self.xspice_touched_digital_nodes.push(node);
        }
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event wave");
        dispatch.mark_fanout_dirty(
            &mut self.xspice_instances,
            EventInputKind::Digital,
            &self.xspice_touched_digital_nodes,
        );
        dispatch.record_fanout_pending(
            &mut self.xspice_dispatch_pending,
            EventInputKind::Digital,
            &self.xspice_touched_digital_nodes,
        );
    }

    #[cfg(feature = "veriloga")]
    fn observe_xspice_shared_inout(
        &mut self,
        wave: &XspiceActiveWave,
        owner: usize,
        target: &crate::xspice::event_scheduler::EventTarget,
        value: crate::xspice::DigitalValue,
    ) {
        if self.xspice_instances[owner]
            .make_mut()
            .observe_other_digital_drivers(&target.port_name, target.driver_index, value, wave.time)
        {
            self.xspice_dispatch_pending.insert(owner);
        }
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn observe_xspice_shared_real_inputs(
        &mut self,
        wave: &mut XspiceActiveWave,
        values: &[(NodeId, Value)],
    ) {
        wave.inputs_from_hdl |= !values.is_empty();
        self.xspice_touched_real_nodes.clear();
        for &(node, value) in values {
            if node == 0 {
                continue;
            }
            let state = &self.scheduler.xspice_event_values;
            if state.real_values.get(&node).map(|v| v.to_bits()) == Some(value.to_bits())
                && state.real_event_times.get(&node) == Some(&wave.time)
            {
                continue;
            }
            let state = self.scheduler.xspice_event_values.make_mut();
            state.real_values.insert(node, value);
            state.real_event_times.insert(node, wave.time);
            self.xspice_touched_real_nodes.push(node);
        }
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event wave");
        dispatch.mark_fanout_dirty(
            &mut self.xspice_instances,
            EventInputKind::Real,
            &self.xspice_touched_real_nodes,
        );
        dispatch.record_fanout_pending(
            &mut self.xspice_dispatch_pending,
            EventInputKind::Real,
            &self.xspice_touched_real_nodes,
        );
    }

    /// Execute one due-event/dirty-fanout wave, then yield to the circuit.
    /// True requests another Active wave; only false permits later HDL regions.
    pub(crate) fn step_xspice_active_wave(
        &mut self,
        wave: &mut XspiceActiveWave,
        solution: &[Value],
    ) -> crate::xspice::CmResult<bool> {
        self.step_xspice_active_wave_with_resolver(wave, solution, &mut LocalDigitalResolver)
    }

    fn step_xspice_active_wave_with_resolver(
        &mut self,
        wave: &mut XspiceActiveWave,
        solution: &[Value],
        resolver: &mut impl XspiceDigitalResolver,
    ) -> crate::xspice::CmResult<bool> {
        let time = wave.time;
        let timestep = wave.timestep;
        let analysis = wave.analysis;
        let phase = wave.phase;
        let companion_coefficients = wave.coefficients;
        let xyce_one_step_order2 = wave.xyce_one_step_order2;
        let coincidence = wave.coincidence;
        let operating_point_load = wave.operating_point_load;
        // An event no further ahead than the window the wave's models count
        // as now is delivered at this timepoint, as the model that scheduled
        // it acts on its own instants (`CmContext::is_due`); a consumer dates
        // its response from the event's own time. Coupled event nets keep the
        // exact drain: their keys are landed on the analog lattice, and the
        // accepted queue a checkpoint carries is settled at the accepted time.
        // The last landing may reach the segment stop early but must leave
        // later events pending, including those inside its usual window.
        let (event_stop, drain_through) = if analysis == crate::xspice::AnalysisType::Transient
            && !self.has_coupled_event_nets()
        {
            (
                self.xspice_event_stop,
                (time + coincidence).min(self.xspice_event_stop),
            )
        } else {
            (Value::INFINITY, time)
        };
        let current_source_values = &wave.current_source_values;
        let analog_transitions = &mut wave.analog_transitions;
        let pass = wave.pass;
        let adcs_open = wave
            .adcs_released_in
            .is_some_and(|released| pass > released);
        let opens_settle = std::mem::take(&mut wave.inputs_from_hdl) || adcs_open || pass == 0;
        let num_nodes = self.num_nodes;
        let event_loads = &self.xspice_event_loads;
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event wave");
        let max_event_passes = self
            .scheduler
            .xspice_max_event_passes
            .unwrap_or_else(|| dispatch.max_event_passes());
        // Non-transient evaluations run every model body, as before. Only
        // transient event-only models can use dirty-input dispatch.
        let dirty_dispatch_applies = analysis == crate::xspice::AnalysisType::Transient;
        // The design an HDL port's converter reads its drive from.
        #[cfg(feature = "veriloga")]
        let hdl_owner = self.scheduler.mixed_digital_coordinator.as_ref();
        #[cfg(feature = "veriloga")]
        let hdl_bindings = self.scheduler.mixed_xspice_bindings.as_deref();
        // Shared handles, not mutable views of their contents: a pass that
        // drains nothing and schedules nothing must leave the event world
        // still shared with the rollback snapshot.
        let event_values = &mut self.scheduler.xspice_event_values;
        let event_queue = &mut self.scheduler.xspice_event_queue;
        let touched_digital_nodes = &mut self.xspice_touched_digital_nodes;
        let touched_real_nodes = &mut self.xspice_touched_real_nodes;
        let instances = &mut self.xspice_instances;
        let pending = &mut self.xspice_dispatch_pending;
        let next_pending = &mut self.xspice_dispatch_next_pending;
        next_pending.clear();
        // The latest instant this pass drains an event at; see
        // `XspiceActiveWave::settle_instant`.
        let mut drained_at = Value::NEG_INFINITY;
        let mut changed = match apply_xspice_events_with_resolver(
            event_values,
            event_queue,
            touched_digital_nodes,
            touched_real_nodes,
            drain_through,
            resolver,
            &mut drained_at,
        ) {
            Ok(changed) => changed,
            Err(error) => {
                // A drain that fails mid-slot has already applied the
                // events it executed, so the flags are owed before the
                // error leaves. Only the diagnostic path continues from
                // here, and it must not read a stale flag.
                mark_drained_fanout_dirty(
                    dispatch,
                    instances,
                    touched_digital_nodes,
                    touched_real_nodes,
                );
                let message = match &error {
                    crate::xspice::CmError::EvaluationError(message) => message.clone(),
                    _ => error.to_string(),
                };
                if self.xspice_evaluation_error.is_none() {
                    self.xspice_evaluation_error = Some(message.clone());
                }
                return Err(error);
            }
        };
        // What the drain just touched is owed an evaluation in *this*
        // pass, which is what the node-list dispatch this replaced did.
        mark_drained_fanout_dirty(
            dispatch,
            instances,
            touched_digital_nodes,
            touched_real_nodes,
        );
        dispatch.record_fanout_pending(pending, EventInputKind::Digital, touched_digital_nodes);
        dispatch.record_fanout_pending(pending, EventInputKind::Real, touched_real_nodes);
        // The opening pass is owed to every instance, and the quiet-input check
        // below is the only thing that narrows it: an instance with no input
        // ports at all — `d_pullup`, `d_pulldown` — is reached by no net's
        // fan-out and would otherwise never run even once. In a transient that
        // check skips every instance but the ones it does not apply to and the
        // ones with dirty inputs, and a dirty input is a write, so the pass
        // walks those two sets and asks nobody else. An event drained part way
        // through dirties the gates it feeds, which registers them, so the
        // ones later in the order still run in this pass.
        let opening = pass == 0;
        let every_instance = opening && !dirty_dispatch_applies;
        if opening {
            // Whoever marked an instance before the wave's first pass marked
            // one this pass is owed to anyway.
            pending.clear();
        }

        let mut converter_outputs = Vec::new();
        let mut from = 0;
        loop {
            let next = if every_instance {
                (from < instances.len()).then_some(from)
            } else if opening {
                let always = dispatch.always_evaluated().next_from(from);
                let written = instances.next_written(from);
                match (always, written) {
                    (Some(always), Some(written)) => Some(always.min(written)),
                    (always, written) => always.or(written),
                }
            } else {
                pending.next_from(from)
            };
            // Every instance the walk passes over, asked the long way.
            #[cfg(debug_assertions)]
            if opening {
                for skipped in &instances[from..next.unwrap_or(instances.len())] {
                    assert!(
                        !skipped.event_inputs_dirty() && skipped.supports_event_dirty_dispatch(),
                        "code-model instance '{}' is owed an evaluation the opening pass skips",
                        skipped.name
                    );
                    skipped.debug_assert_event_inputs_quiet(
                        solution,
                        num_nodes,
                        XspiceEventInputs {
                            digital_values: &event_values.digital_values,
                            digital_event_times: &event_values.digital_event_times,
                            event_total_loads: event_loads,
                            real_values: &event_values.real_values,
                            real_event_times: &event_values.real_event_times,
                        },
                        current_source_values,
                        analog_transitions,
                        analysis,
                    );
                }
            }
            let Some(index) = next else {
                break;
            };
            from = index + 1;
            // Read-only until the skip check has had its say: an instance
            // the dispatch skips must stay shared with the rollback
            // snapshot, or the copy this whole arrangement defers happens
            // anyway.
            let instance = &instances[index];
            if wave.interpolated && !instance.has_only_event_connections() {
                wave.analog_feedback = true;
                continue;
            }
            if dirty_dispatch_applies
                && dispatch.is_dirty_dispatched(index)
                && !instance.event_inputs_dirty()
            {
                #[cfg(debug_assertions)]
                instance.debug_assert_event_inputs_quiet(
                    solution,
                    num_nodes,
                    XspiceEventInputs {
                        digital_values: &event_values.digital_values,
                        digital_event_times: &event_values.digital_event_times,
                        event_total_loads: event_loads,
                        real_values: &event_values.real_values,
                        real_event_times: &event_values.real_event_times,
                    },
                    current_source_values,
                    analog_transitions,
                    analysis,
                );
                continue;
            }

            // Past the skip check, so this instance is one the dispatch
            // did not avoid. Counted here rather than at `evaluate` so the
            // tally is of settle-loop work, not of every path that happens
            // to call a model.
            crate::xspice::settle_cost::note_instance_evaluation();
            let instance = instances[index].make_mut();
            instance.update_committed_digital_outputs(
                &event_values.digital_drivers,
                time,
                |node| resolver.owns(node),
            );
            // A converter on an HDL port has analog outputs, so no dispatch
            // skips it: the drive it reads is refreshed here, every time, from
            // the trial that owns the design or else the circuit's own copy.
            #[cfg(feature = "veriloga")]
            if instance.reads_hdl_drives() {
                instance.refresh_hdl_drives(|node| {
                    resolver.hdl_drive(node).or_else(|| {
                        let converters = hdl_bindings
                            .map_or(&[][..], |bindings| bindings.converter_drivers(node));
                        hdl_owner?.event_node_drive(node, converters)
                    })
                });
            }
            instance.set_transient_companion_coefficients(companion_coefficients);
            instance.set_xyce_one_step_order2(xyce_one_step_order2);
            instance.set_code_model_coincidence(coincidence);
            instance.set_event_stop(event_stop);
            instance.set_operating_point_load(operating_point_load);
            if let Err(e) = instance.update_inputs_with_analog_transitions(
                solution,
                num_nodes,
                XspiceEventInputs {
                    digital_values: &event_values.digital_values,
                    digital_event_times: &event_values.digital_event_times,
                    event_total_loads: event_loads,
                    real_values: &event_values.real_values,
                    real_event_times: &event_values.real_event_times,
                },
                current_source_values,
                analog_transitions,
            ) {
                let message = format!("{}: {}", instance.name, e);
                if self.xspice_evaluation_error.is_none() {
                    self.xspice_evaluation_error = Some(message.clone());
                }
                return Err(crate::xspice::CmError::EvaluationError(message));
            }

            // Refresh even deferred inputs: root detection samples this exact
            // connected quantity before the model changes state or emits edges.
            if wave.defer_mixed_adc && instance.has_mixed_input_thresholds() {
                continue;
            }
            // Who puts a failed evaluation back. A standalone acceptance's
            // caller restores every instance. A probe's caller restores every
            // instance its image holds -- all but the live-probed ones, which
            // never reach here -- and reads only instances with an analog
            // stamp surface before it does; an instance without one cannot be
            // observed between the failure and the restore.
            let recovery = if wave.restored_by_caller
                || (phase == crate::xspice::EvaluationPhase::RollbackableProbe
                    && !instance.has_analog_stamp_surface())
            {
                crate::xspice::EvaluationRecovery::Caller
            } else {
                crate::xspice::EvaluationRecovery::Instance
            };
            // Both trials of a transient step pass here, the standalone probe
            // and the joint one with a Verilog design.
            let tracks_iterates = instance.limits_output_rate()
                && wave.at_candidate
                && analysis == crate::xspice::AnalysisType::Transient
                && matches!(
                    phase,
                    crate::xspice::EvaluationPhase::RollbackableProbe
                        | crate::xspice::EvaluationPhase::CircuitTrial
                );
            if tracks_iterates {
                *instance.rate_limit_iterates_mut() =
                    Some(self.xspice_output_iterates.rate_limited.lend(index));
            }
            let evaluated =
                instance.evaluate_with_recovery(time, timestep, analysis, phase, recovery);
            if tracks_iterates && let Some(lent) = instance.rate_limit_iterates_mut().take() {
                self.xspice_output_iterates.rate_limited.put_back(lent);
            }
            if let Err(e) = evaluated {
                let message = format!("{}: {}", instance.name, e);
                if self.xspice_evaluation_error.is_none() {
                    self.xspice_evaluation_error = Some(message.clone());
                }
                return Err(crate::xspice::CmError::EvaluationError(message));
            }
            for (key, transition) in instance.analog_output_transitions() {
                analog_transitions.insert(key, transition);
            }

            // Sample all mixed input converters before publishing any bit.
            // A vector comparison must never see an intermediate bus word.
            if instance.has_mixed_input_thresholds() {
                if instance.has_pending_events() {
                    converter_outputs.push(index);
                }
                continue;
            }

            // Asking first keeps the sweep off the copy-on-write path for
            // every instance whose evaluation queued no output, which on a
            // settling gate-level design is nearly all of them. The drain
            // this replaces would have moved an empty pending list into
            // the scheduler and copied it to do so.
            if instance.has_pending_events() {
                instance.schedule_events(event_queue.make_mut(), time);
            }
            let instance_changed = match apply_xspice_events_with_resolver(
                event_values,
                event_queue,
                touched_digital_nodes,
                touched_real_nodes,
                drain_through,
                resolver,
                &mut drained_at,
            ) {
                Ok(changed) => changed,
                Err(error) => {
                    mark_drained_fanout_dirty(
                        dispatch,
                        instances,
                        touched_digital_nodes,
                        touched_real_nodes,
                    );
                    let message = match &error {
                        crate::xspice::CmError::EvaluationError(message) => message.clone(),
                        _ => error.to_string(),
                    };
                    if self.xspice_evaluation_error.is_none() {
                        self.xspice_evaluation_error = Some(message.clone());
                    }
                    return Err(error);
                }
            };
            // A driver reached these nets whether or not the resolved
            // value moved, so the persistent flags are owed either way.
            mark_drained_fanout_dirty(
                dispatch,
                instances,
                touched_digital_nodes,
                touched_real_nodes,
            );
            if instance_changed {
                changed = true;
                // Owed to the *next* pass, not this one: an instance
                // already walked past keeps its place in registration
                // order rather than being revisited out of turn. Gating
                // this on `instance_changed` is what the node-list
                // dispatch it replaces did.
                dispatch.record_fanout_pending(
                    next_pending,
                    EventInputKind::Digital,
                    touched_digital_nodes,
                );
                dispatch.record_fanout_pending(
                    next_pending,
                    EventInputKind::Real,
                    touched_real_nodes,
                );
            }
        }

        if !converter_outputs.is_empty() {
            // Compare the whole batch with one fixed queued group. Only
            // independent A/D drivers at its first date can supply that
            // date. A gate at the same date or in between forbids a move.
            #[cfg(feature = "veriloga")]
            if let Some(grid) = event_queue.lattice()
                && let Some(at) = event_queue.next_event_time()
                && at > time
                && let Some(last) = converter_outputs
                    .iter()
                    .filter_map(|&index| {
                        instances[index].last_adc_arrival_near(at, grid.window(at))
                    })
                    .reduce(f64::max)
            {
                let prior: rustc_hash::FxHashSet<_> = dispatch
                    .threshold_instances(instances)
                    .iter()
                    .map(|&index| index as usize)
                    .filter(|index| converter_outputs.binary_search(index).is_err())
                    .map(|index| instances[index].name.as_str())
                    .collect();
                if event_queue.isolated_group(at, last, |owner| prior.contains(owner)) {
                    for &index in &converter_outputs {
                        instances[index].make_mut().align_adc_arrival(at, grid);
                    }
                }
            }
            for index in converter_outputs {
                instances[index]
                    .make_mut()
                    .schedule_events(event_queue.make_mut(), time);
            }
            let drained = apply_xspice_events_with_resolver(
                event_values,
                event_queue,
                touched_digital_nodes,
                touched_real_nodes,
                drain_through,
                resolver,
                &mut drained_at,
            );
            mark_drained_fanout_dirty(
                dispatch,
                instances,
                touched_digital_nodes,
                touched_real_nodes,
            );
            changed |= drained?;
            dispatch.record_fanout_pending(
                next_pending,
                EventInputKind::Digital,
                touched_digital_nodes,
            );
            dispatch.record_fanout_pending(next_pending, EventInputKind::Real, touched_real_nodes);
        }

        // This pass is over, and so is what was owed to it.
        pending.clear();
        wave.pass += 1;
        if !changed {
            return Ok(false);
        }

        // Something moved, so another pass is owed. The scheduler is what
        // decides the network has stopped converging: past ngspice's
        // `max_event_passes` of this wave.
        //
        // Unguarded on purpose: reaching here means a drain returned
        // `true`, which it can only do past its emptiness check, so the
        // scheduler is already unshared and this mutable view copies
        // nothing.
        // The slot is the one the drains opened, at the same bound. A pass
        // that drained events of a later instant than the settle's carries
        // that instant's work, which ngspice settles in an EVTiter call of
        // its own (spicelib/analysis/dctran.c:613-623 dequeues and iterates
        // each event time up to the next analog point in turn): the passes
        // are counted again from it.
        let moved_on = drained_at > wave.settle_instant;
        wave.settle_instant = wave.settle_instant.max(drained_at);
        if adcs_open {
            wave.adcs_released_in = None;
        }
        if let Err(error) = event_queue.make_mut().note_settle_pass(
            drain_through,
            opens_settle || moved_on,
            max_event_passes,
        ) {
            let message = xspice_event_settling_message(
                time,
                &error,
                self.scheduler.xspice_max_event_passes.is_some(),
            );
            if self.xspice_evaluation_error.is_none() {
                self.xspice_evaluation_error = Some(message.clone());
            }
            return Err(crate::xspice::CmError::EvaluationError(message));
        }
        std::mem::swap(
            &mut self.xspice_dispatch_pending,
            &mut self.xspice_dispatch_next_pending,
        );
        Ok(true)
    }

    /// Consume the first XSPICE evaluation error recorded during this analysis.
    pub(crate) fn take_xspice_evaluation_error(&mut self) -> Option<String> {
        self.xspice_evaluation_error.take()
    }

    /// Enable only the selected waveform nodes after transient initialization.
    pub(crate) fn configure_event_traces(&mut self, retained: &[bool]) {
        let retained: std::sync::Arc<[bool]> = retained.into();
        self.scheduler
            .xspice_event_values
            .make_mut()
            .traces
            .configure(retained.clone());
        #[cfg(feature = "veriloga")]
        if let Some(coordinator) = &mut self.scheduler.mixed_digital_coordinator {
            coordinator.configure_traces(&self.mixed_signal_hosts, retained);
        }
        #[cfg(feature = "veriloga")]
        self.prepare_published_hdl_nets();
        self.scheduler.event_changes.clear();
        self.scheduler.held_event_nets.clear();
    }

    /// Take what the event nets did since the last accepted point: the value
    /// changes of the traced ones into `points`, and every net that may have
    /// moved, with the ones held over from the last point, into
    /// [`Self::changed_event_nets`].
    pub(crate) fn drain_event_changes(
        &mut self,
        points: &mut Vec<crate::xspice::event_trace::EventTracePoint>,
    ) {
        points.clear();
        let mut changes = std::mem::take(&mut self.scheduler.event_changes);
        changes.clear();
        std::mem::swap(points, &mut changes.points);
        changes.nets.append(&mut self.scheduler.held_event_nets);
        if !self.scheduler.xspice_event_values.traces.is_empty() {
            self.scheduler
                .xspice_event_values
                .make_mut()
                .traces
                .drain_into(&mut changes);
        }
        #[cfg(feature = "veriloga")]
        if let Some(coordinator) = &mut self.scheduler.mixed_digital_coordinator {
            coordinator.drain_traces(&mut changes);
        }
        changes.nets.sort_unstable();
        changes.nets.dedup();
        std::mem::swap(points, &mut changes.points);
        self.scheduler.event_changes = changes;
    }

    /// The event nets the accepted point being published may have moved,
    /// ascending: the only ones whose committed value can differ from the
    /// last point's.
    pub(crate) fn changed_event_nets(&self) -> &[NodeId] {
        &self.scheduler.event_changes.nets
    }

    /// Publish `node` at the next accepted point too, changed or not.
    pub(crate) fn hold_event_net(&mut self, node: NodeId) {
        self.scheduler.held_event_nets.push(node);
    }

    /// The committed value of digital net `node`: its entry of
    /// [`Self::fill_xspice_digital_snapshot`].
    pub(crate) fn committed_digital_value(
        &self,
        node: NodeId,
    ) -> Option<crate::xspice::DigitalValue> {
        if node == 0 {
            return None;
        }
        #[cfg(feature = "veriloga")]
        if self
            .scheduler
            .mixed_xspice_bindings
            .as_ref()
            .is_some_and(|bindings| bindings.contains_node(node))
        {
            return self.published_hdl_digital_value(node);
        }
        let value = self
            .scheduler
            .xspice_event_values
            .digital_values
            .get(&node)
            .copied();
        #[cfg(feature = "veriloga")]
        let value = value.or_else(|| self.published_hdl_digital_value(node));
        value
    }

    /// The committed value of real net `node`, if it has published one.
    pub(crate) fn committed_real_value(&self, node: NodeId) -> Option<Value> {
        #[cfg(feature = "veriloga")]
        if self
            .scheduler
            .mixed_xspice_bindings
            .as_ref()
            .is_some_and(|bindings| bindings.contains_real_node(node))
        {
            return self.published_hdl_real_value(node);
        }
        let value = (node > 0)
            .then(|| self.scheduler.xspice_event_values.real_values.get(&node))
            .flatten()
            .copied();
        #[cfg(feature = "veriloga")]
        let value = value.or_else(|| self.published_hdl_real_value(node));
        value
    }

    /// Debug-build comparison of snapshots kept up to date net by net with
    /// ones filled from every net: a difference is a net something wrote
    /// without naming it to the journals. `real` leaves out what `published`
    /// rejects.
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_event_snapshots(
        &self,
        digital: &[(NodeId, crate::xspice::DigitalValue)],
        real: &[(NodeId, Value)],
        published: impl Fn(Value) -> bool,
    ) {
        let mut every_digital = Vec::new();
        self.fill_xspice_digital_snapshot(&mut every_digital);
        assert_eq!(
            digital, every_digital,
            "a digital net changed without being named to the event journals"
        );
        let mut every_real = Vec::new();
        self.fill_xspice_real_snapshot(&mut every_real);
        every_real.retain(|&(_, value)| published(value));
        assert!(
            real.len() == every_real.len()
                && real
                    .iter()
                    .zip(&every_real)
                    .all(|(kept, now)| kept.0 == now.0 && kept.1.to_bits() == now.1.to_bits()),
            "a real net changed without being named to the event journals: {real:?} kept, \
             {every_real:?} committed"
        );
    }

    /// Fill a reusable snapshot of committed event-driven digital node values.
    ///
    /// XSPICE's resolved event nodes and the boundary nets of any instantiated
    /// mixed Verilog-AMS module go into one vector, because they answer one
    /// question — what four-state value did this net hold at this accepted
    /// timepoint — and because `TransientResult::record_digital_snapshot` is
    /// the single writer of the digital trace channel. A circuit with no mixed
    /// module appends nothing, so the snapshot is the one it always was.
    pub(crate) fn fill_xspice_digital_snapshot(
        &self,
        snapshot: &mut Vec<(NodeId, crate::xspice::DigitalValue)>,
    ) {
        snapshot.clear();
        snapshot.extend(
            self.scheduler
                .xspice_event_values
                .digital_values
                .iter()
                .filter_map(|(&node_id, &value)| {
                    if node_id == 0 {
                        return None;
                    }
                    #[cfg(feature = "veriloga")]
                    if self
                        .scheduler
                        .mixed_xspice_bindings
                        .as_ref()
                        .is_some_and(|bindings| bindings.contains_node(node_id))
                    {
                        return None;
                    }
                    Some((node_id, value))
                }),
        );
        #[cfg(feature = "veriloga")]
        self.append_mixed_digital_snapshot(snapshot);
        // Stable and then deduplicated, so the snapshot is a function from node
        // to value: one node, one committed value, whichever half of the
        // circuit published it. XSPICE's own event nodes and the mixed
        // boundaries are disjoint by construction — a net shared with an HDL
        // port is filtered out above and republished by the coordinator — so
        // the deduplication removes nothing today. It is here because
        // `record_digital_snapshot` writes a trace point per entry, and a
        // second entry for a node it has already written at this timepoint is
        // a zero-width glitch rather than an event.
        snapshot.sort_by_key(|(node_id, _)| *node_id);
        snapshot.dedup_by_key(|(node_id, _)| *node_id);
    }

    /// Fill a reusable snapshot of committed XSPICE and shared HDL real values.
    pub(crate) fn fill_xspice_real_snapshot(&self, snapshot: &mut Vec<(NodeId, Value)>) {
        snapshot.clear();
        let xspice_owns = |node_id: NodeId| {
            #[cfg(feature = "veriloga")]
            if self
                .scheduler
                .mixed_xspice_bindings
                .as_ref()
                .is_some_and(|bindings| bindings.contains_real_node(node_id))
            {
                return false;
            }
            node_id > 0
        };
        snapshot.extend(
            self.scheduler
                .xspice_event_values
                .real_values
                .iter()
                .filter_map(|(&node, &value)| xspice_owns(node).then_some((node, value))),
        );
        #[cfg(feature = "veriloga")]
        if let Some(digital) = &self.scheduler.mixed_digital_coordinator {
            snapshot.extend(digital.real_event_values());
            // A real port moved onto a converter's endpoint publishes the
            // endpoint's value on its deck net too, a driver ahead of a reader.
            let mut deck = Vec::new();
            for host in &self.mixed_signal_hosts {
                host.real_boundary_trace_bindings(|node, endpoint, source| {
                    if let Some(&(_, value)) = snapshot.iter().find(|(id, _)| *id == endpoint) {
                        let sampled = source == crate::xspice::verilog::BoundaryBitSource::Sampled;
                        deck.push((node, sampled, value));
                    }
                });
            }
            deck.sort_by_key(|&(node, sampled, _)| (node, sampled));
            deck.dedup_by_key(|entry| entry.0);
            snapshot.extend(deck.into_iter().map(|(node, _, value)| (node, value)));
        }
        // Real code-model outputs hold zero before their first event. A
        // model need not post that unchanged level, so include it in the
        // initial or resumed snapshot without scheduling an input change.
        // A reader alone drives nothing. Shared nets belong to the HDL
        // resolver, including when it holds a four-state value.
        for instance in &self.xspice_instances {
            for (port, connection) in instance.ports().iter().zip(instance.connections()) {
                if port.direction == crate::xspice::PortDirection::In {
                    continue;
                }
                for node in connection.real_nodes() {
                    if xspice_owns(node) && self.committed_real_value(node).is_none() {
                        snapshot.push((node, 0.0));
                    }
                }
            }
        }
        snapshot.sort_unstable_by_key(|(node_id, _)| *node_id);
        snapshot.dedup_by_key(|(node_id, _)| *node_id);
    }

    /// Drain absolute transient breakpoint requests emitted by XSPICE models,
    /// the temporary ones after the others.
    #[cfg(test)]
    pub(crate) fn take_xspice_requested_breakpoints(&mut self) -> Vec<Value> {
        let mut breakpoints = Vec::new();
        let mut landings = Vec::new();
        self.drain_xspice_requested_breakpoints(
            |time| breakpoints.push(time),
            |_| {},
            |time| landings.push(time),
        );
        breakpoints.extend(landings);
        breakpoints
    }

    /// Drain XSPICE breakpoint requests directly into a caller-provided sink,
    /// and the ones among them that complete a zero-duration edge into
    /// `edge_completion` as well. The temporary requests, the instants to land
    /// on without restarting, go to `landing` alone.
    pub(crate) fn drain_xspice_requested_breakpoints<F, G, H>(
        &mut self,
        mut sink: F,
        mut edge_completion: G,
        mut landing: H,
    ) where
        F: FnMut(Value),
        G: FnMut(Value),
        H: FnMut(Value),
    {
        self.xspice_instances.debug_assert_rest_is_settled();
        let mut from = 0;
        while let Some(index) = self.xspice_instances.next_written(from) {
            from = index + 1;
            // Asking first keeps the sweep off the copy-on-write path for
            // every instance that requested nothing.
            if !self.xspice_instances[index].has_requested_breakpoints() {
                continue;
            }
            let instance = self.xspice_instances[index].make_mut();
            for time in instance.drain_requested_edge_completions() {
                edge_completion(time);
            }
            for time in instance.drain_requested_breakpoints() {
                sink(time);
            }
            for time in instance.drain_requested_landings() {
                landing(time);
            }
        }
    }

    /// Evaluate and stamp XSPICE for a transient solver trial without committing
    /// code-model state. The matrix/RHS receive the trial contributions, while
    /// digital queues, event timestamps, and model contexts are restored before
    /// the solver decides whether the step is accepted.
    pub(crate) fn stamp_xspice_transient_trial(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        timestep: Value,
        voltages: &[Value],
    ) -> Result<(), crate::device::StampError> {
        self.stamp_xspice_transient_trial_with_coefficients(
            matrix,
            rhs,
            time,
            timestep,
            voltages,
            XspiceCompanionPolicy {
                coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(
                ),
                xyce_one_step_order2: false,
            },
        )
    }

    /// Evaluate and stamp a transient trial using the engine's companion
    /// coefficients.  Trial state is still restored before returning.
    pub(crate) fn stamp_xspice_transient_trial_with_coefficients(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
        timestep: Value,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
    ) -> Result<(), crate::device::StampError> {
        if !self.has_independent_xspice_evaluation() {
            return Ok(());
        }
        let XspiceCompanionPolicy {
            coefficients,
            xyce_one_step_order2,
        } = companion;
        let snapshot = self.capture_xspice_trial_state();
        if let Err(e) = self.try_evaluate_xspice_with_analysis_phase_and_coefficients(
            time,
            timestep,
            voltages,
            crate::xspice::AnalysisType::Transient,
            crate::xspice::EvaluationPhase::RollbackableProbe,
            XspiceCompanionPolicy {
                coefficients,
                xyce_one_step_order2,
            },
        ) {
            self.warn_xspice_evaluation(time, &e);
        }
        let stamped = self.stamp_xspice(matrix, rhs);
        self.restore_xspice_trial_state(snapshot);
        stamped
    }

    /// Evaluate XSPICE for an accepted transient timepoint without advancing
    /// committed model state.  The accepted-phase evaluation queues the
    /// static output stamps consumed by Xyce's OneStep history snapshot; the
    /// caller must invoke [`Self::accept_xspice_timestep`] after that snapshot
    /// has been captured.
    pub(crate) fn evaluate_xspice_transient_timestep_with_coefficients(
        &mut self,
        time: Value,
        timestep: Value,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
    ) -> crate::xspice::CmResult<()> {
        // The caller's acceptance rollback (`capture_xspice_acceptance`) puts
        // every instance back if this fails; an instance need not also back
        // itself up.
        self.try_evaluate_xspice_restored_by(
            time,
            timestep,
            voltages,
            crate::xspice::AnalysisType::Transient,
            crate::xspice::EvaluationPhase::AcceptedStep,
            companion,
            true,
        )
    }

    /// Capture the state a trial evaluation can write. See [`XspiceTrialState`].
    pub(crate) fn capture_xspice_trial_state(&mut self) -> XspiceTrialState {
        XspiceTrialState {
            instances: self.xspice_instances.open_rollback(true),
            values: self.scheduler.xspice_event_values.clone(),
            queue: self.scheduler.xspice_event_queue.clone(),
        }
    }

    /// Put back what a trial evaluation wrote.
    pub(crate) fn restore_xspice_trial_state(&mut self, trial: XspiceTrialState) {
        self.xspice_instances.restore_rollback(trial.instances);
        self.scheduler.xspice_event_values = trial.values;
        self.scheduler.xspice_event_queue = trial.queue;
    }

    pub(crate) fn capture_xspice_acceptance(&mut self) -> XspiceAcceptanceRollback {
        XspiceAcceptanceRollback {
            instances: self.xspice_instances.open_rollback(false),
            values: self.scheduler.xspice_event_values.clone(),
            queue: self.scheduler.xspice_event_queue.clone(),
            error: self.xspice_evaluation_error.clone(),
        }
    }

    /// Keep what was staged since `rollback` was captured.
    pub(crate) fn commit_xspice_acceptance(&mut self, rollback: XspiceAcceptanceRollback) {
        self.xspice_instances.commit_rollback(rollback.instances);
    }

    pub(crate) fn restore_xspice_acceptance(&mut self, rollback: XspiceAcceptanceRollback) {
        self.xspice_instances.restore_rollback(rollback.instances);
        self.scheduler.xspice_event_values = rollback.values;
        self.scheduler.xspice_event_queue = rollback.queue;
        self.xspice_evaluation_error = rollback.error;
        // The outputs belonged to the attempt this undoes. Where the
        // rate-limited ones stood stays: a joint trial comes through here
        // after every iterate, and the next iterate asks for it.
        self.xspice_output_iterates.forget_outputs();
    }

    /// Standalone XSPICE acceptance has the same failure contract as the joint
    /// circuit barrier: restore model state and pending events before reporting.
    #[cfg(test)]
    pub(crate) fn accept_xspice_transient_timestep_with_coefficients(
        &mut self,
        time: Value,
        timestep: Value,
        voltages: &[Value],
        companion: XspiceCompanionPolicy<'_>,
    ) -> crate::xspice::CmResult<()> {
        let rollback = self.capture_xspice_acceptance();
        if let Err(error) = self.evaluate_xspice_transient_timestep_with_coefficients(
            time, timestep, voltages, companion,
        ) {
            self.restore_xspice_acceptance(rollback);
            return Err(error);
        }
        self.accept_xspice_timestep();
        self.commit_xspice_acceptance(rollback);
        Ok(())
    }

    /// Stamp XSPICE analog contributions into matrix and RHS
    ///
    /// After evaluation, analog code models produce conductance and current
    /// contributions that must be stamped into the MNA system.
    ///
    /// A non-finite output value, self-conductance or input partial is a
    /// rejectable iterate for the instance that produced it: see
    /// `note_non_finite_output` for why, and for what the `cm_` ABI can and
    /// cannot say about it.
    pub fn stamp_xspice(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) -> Result<(), crate::device::StampError> {
        let num_nodes = self.num_nodes;

        #[inline]
        fn add_matrix_if_present(matrix: &mut StaticMatrix, row: usize, col: usize, value: Value) {
            if matrix.get_index(row, col).is_some() {
                matrix.add(row, col, value);
            } else {
                log::debug!(
                    "Code-model stamp ({}, {}) missing from matrix topology",
                    row,
                    col
                );
            }
        }

        #[inline]
        fn add_rhs_if_present(rhs: &mut [Value], index: usize, value: Value) {
            if let Some(entry) = rhs.get_mut(index) {
                *entry += value;
            } else {
                log::debug!(
                    "Code-model RHS stamp {} outside RHS size {}",
                    index,
                    rhs.len()
                );
            }
        }

        #[inline]
        fn stamp_current_output_source(
            matrix: &mut StaticMatrix,
            rhs: &mut [Value],
            pos: usize,
            neg: usize,
            conductance: Value,
            current: Value,
        ) {
            if pos > 0 {
                let pos_row = pos - 1;
                add_matrix_if_present(matrix, pos_row, pos_row, conductance);
                if neg > 0 {
                    add_matrix_if_present(matrix, pos_row, neg - 1, -conductance);
                }
                add_rhs_if_present(rhs, pos_row, -current);
            }
            if neg > 0 {
                let neg_row = neg - 1;
                if pos > 0 {
                    add_matrix_if_present(matrix, neg_row, pos - 1, -conductance);
                }
                add_matrix_if_present(matrix, neg_row, neg_row, conductance);
                add_rhs_if_present(rhs, neg_row, current);
            }
        }

        #[inline]
        fn current_output_self_conductance(
            port: &crate::xspice::PortSpec,
            conductance: Value,
        ) -> Value {
            match port.default_type {
                crate::xspice::PortType::Current
                | crate::xspice::PortType::DifferentialCurrent
                | crate::xspice::PortType::Conductance
                | crate::xspice::PortType::DifferentialConductance => conductance,
                _ => 0.0,
            }
        }

        #[inline]
        fn stamp_legacy_nodal_output(
            matrix: &mut StaticMatrix,
            rhs: &mut [Value],
            connection: &crate::xspice::PortConnection,
            conductance: Value,
            current: Value,
        ) {
            match connection {
                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                    let row = *node - 1;
                    add_matrix_if_present(matrix, row, row, conductance);
                    add_rhs_if_present(rhs, row, current);
                }
                crate::xspice::PortConnection::Differential(pos, neg)
                | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                    if *pos > 0 {
                        let pos_row = *pos - 1;
                        add_matrix_if_present(matrix, pos_row, pos_row, conductance);
                        if *neg > 0 {
                            add_matrix_if_present(matrix, pos_row, *neg - 1, -conductance);
                        }
                        add_rhs_if_present(rhs, pos_row, current);
                    }
                    if *neg > 0 {
                        let neg_row = *neg - 1;
                        if *pos > 0 {
                            add_matrix_if_present(matrix, neg_row, *pos - 1, -conductance);
                        }
                        add_matrix_if_present(matrix, neg_row, neg_row, conductance);
                        add_rhs_if_present(rhs, neg_row, -current);
                    }
                }
                _ => {}
            }
        }

        #[inline]
        fn stamp_voltage_control_partial(
            matrix: &mut StaticMatrix,
            branch_row: usize,
            connection: &crate::xspice::PortConnection,
            partial: Value,
            num_nodes: usize,
        ) {
            match connection {
                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                    add_matrix_if_present(matrix, branch_row, *node - 1, -partial);
                }
                crate::xspice::PortConnection::Differential(pos, neg)
                | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                    if *pos > 0 {
                        add_matrix_if_present(matrix, branch_row, *pos - 1, -partial);
                    }
                    if *neg > 0 {
                        add_matrix_if_present(matrix, branch_row, *neg - 1, partial);
                    }
                }
                crate::xspice::PortConnection::CurrentProbe { branch_ordinal, .. }
                | crate::xspice::PortConnection::BranchCurrent { branch_ordinal }
                | crate::xspice::PortConnection::Hybrid { branch_ordinal, .. } => {
                    add_matrix_if_present(
                        matrix,
                        branch_row,
                        num_nodes + *branch_ordinal - 1,
                        -partial,
                    );
                }
                crate::xspice::PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    add_matrix_if_present(
                        matrix,
                        branch_row,
                        num_nodes + *branch_ordinal - 1,
                        -partial,
                    );
                }
                _ => {}
            }
        }

        #[inline]
        fn stamp_voltage_control_vector_partial(
            matrix: &mut StaticMatrix,
            branch_row: usize,
            connection: &crate::xspice::PortConnection,
            index: usize,
            partial: Value,
            num_nodes: usize,
        ) {
            match connection {
                crate::xspice::PortConnection::AnalogVector(nodes) => {
                    if let Some(node) = nodes.get(index)
                        && *node > 0
                    {
                        add_matrix_if_present(matrix, branch_row, *node - 1, -partial);
                    }
                }
                crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                    if let Some(element) = elements.get(index) {
                        if let Some(branch_ordinal) = element.branch_ordinal() {
                            add_matrix_if_present(
                                matrix,
                                branch_row,
                                num_nodes + branch_ordinal - 1,
                                -partial,
                            );
                        } else if let Some((pos, neg)) = element.voltage_control_nodes() {
                            if pos > 0 {
                                add_matrix_if_present(matrix, branch_row, pos - 1, -partial);
                            }
                            if neg > 0 {
                                add_matrix_if_present(matrix, branch_row, neg - 1, partial);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        #[inline]
        fn stamp_current_control_column(
            matrix: &mut StaticMatrix,
            pos: usize,
            neg: usize,
            col: usize,
            partial: Value,
        ) {
            if pos > 0 {
                add_matrix_if_present(matrix, pos - 1, col, partial);
            }
            if neg > 0 {
                add_matrix_if_present(matrix, neg - 1, col, -partial);
            }
        }

        #[inline]
        fn stamp_current_control_partial(
            matrix: &mut StaticMatrix,
            pos: usize,
            neg: usize,
            connection: &crate::xspice::PortConnection,
            partial: Value,
            num_nodes: usize,
        ) {
            match connection {
                crate::xspice::PortConnection::Analog(node) if *node > 0 => {
                    stamp_current_control_column(matrix, pos, neg, *node - 1, partial);
                }
                crate::xspice::PortConnection::Differential(ctrl_pos, ctrl_neg)
                | crate::xspice::PortConnection::VoltageOutput {
                    pos: ctrl_pos,
                    neg: ctrl_neg,
                } => {
                    if *ctrl_pos > 0 {
                        stamp_current_control_column(matrix, pos, neg, *ctrl_pos - 1, partial);
                    }
                    if *ctrl_neg > 0 {
                        stamp_current_control_column(matrix, pos, neg, *ctrl_neg - 1, -partial);
                    }
                }
                crate::xspice::PortConnection::CurrentProbe { branch_ordinal, .. }
                | crate::xspice::PortConnection::BranchCurrent { branch_ordinal }
                | crate::xspice::PortConnection::Hybrid { branch_ordinal, .. } => {
                    stamp_current_control_column(
                        matrix,
                        pos,
                        neg,
                        num_nodes + *branch_ordinal - 1,
                        partial,
                    );
                }
                crate::xspice::PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    stamp_current_control_column(
                        matrix,
                        pos,
                        neg,
                        num_nodes + *branch_ordinal - 1,
                        partial,
                    );
                }
                _ => {}
            }
        }

        #[inline]
        fn stamp_current_control_vector_partial(
            matrix: &mut StaticMatrix,
            pos: usize,
            neg: usize,
            connection: &crate::xspice::PortConnection,
            index: usize,
            partial: Value,
            num_nodes: usize,
        ) {
            match connection {
                crate::xspice::PortConnection::AnalogVector(nodes) => {
                    if let Some(node) = nodes.get(index)
                        && *node > 0
                    {
                        stamp_current_control_column(matrix, pos, neg, *node - 1, partial);
                    }
                }
                crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                    if let Some(element) = elements.get(index) {
                        if let Some(branch_ordinal) = element.branch_ordinal() {
                            stamp_current_control_column(
                                matrix,
                                pos,
                                neg,
                                num_nodes + branch_ordinal - 1,
                                partial,
                            );
                        } else if let Some((ctrl_pos, ctrl_neg)) = element.voltage_control_nodes() {
                            if ctrl_pos > 0 {
                                stamp_current_control_column(
                                    matrix,
                                    pos,
                                    neg,
                                    ctrl_pos - 1,
                                    partial,
                                );
                            }
                            if ctrl_neg > 0 {
                                stamp_current_control_column(
                                    matrix,
                                    pos,
                                    neg,
                                    ctrl_neg - 1,
                                    -partial,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        #[inline]
        fn stamp_current_probe(
            matrix: &mut StaticMatrix,
            pos: usize,
            neg: usize,
            branch_ordinal: usize,
            num_nodes: usize,
        ) {
            let branch = num_nodes + branch_ordinal;
            let branch_row = branch - 1;
            if pos > 0 {
                add_matrix_if_present(matrix, branch_row, pos - 1, 1.0);
                add_matrix_if_present(matrix, pos - 1, branch_row, 1.0);
            }
            if neg > 0 {
                add_matrix_if_present(matrix, branch_row, neg - 1, -1.0);
                add_matrix_if_present(matrix, neg - 1, branch_row, -1.0);
            }
        }

        /// Where one XSPICE output port writes: the MNA system, the instance
        /// and port declaration that name the rows, and the node count that
        /// separates node rows from branch rows.
        struct XspiceOutputStamp<'a, 'b> {
            matrix: &'a mut StaticMatrix,
            rhs: &'a mut [Value],
            instance: &'b crate::xspice::XspiceInstance,
            port: &'b crate::xspice::PortSpec,
            num_nodes: usize,
            /// The first non-finite quantity this assembly saw, if any: see
            /// [`note_non_finite_output`].
            skipped: &'a mut Option<(String, String)>,
        }

        /// Record the first non-finite quantity an XSPICE output produced, and
        /// the instance that produced it.
        ///
        /// The `cm_` ABI has no channel for a code model to refuse a point, so
        /// what it hands back at an iterate its arithmetic could not survive
        /// is NaN or infinity. The engine used to drop such a term from the
        /// Jacobian and solve the system anyway, which is not the system the
        /// model described, and (R1.14-fixes) then warn about it. It is a
        /// rejectable iterate: a code model's output is a function of the
        /// control inputs the solver handed it, exactly as `ln(V(p,n)+0.1)` is
        /// in a Verilog-A module, and R1.14 made that class cut the timestep
        /// or step the sources on every other device route. Ending the run
        /// here instead would make XSPICE the one family that cannot survive
        /// a Newton excursion.
        ///
        /// Only the first is kept: the Newton loop is about to throw this
        /// assembly away, and the instance and port that refused are what the
        /// exhausted-ladder message needs.
        #[inline]
        fn note_non_finite_output(
            skipped: &mut Option<(String, String)>,
            instance: &crate::xspice::XspiceInstance,
            port: &crate::xspice::PortSpec,
            quantity: &str,
            value: Value,
        ) {
            if skipped.is_some() {
                return;
            }
            *skipped = Some((
                instance.name.clone(),
                format!(
                    "code-model instance '{}' output port '{}' evaluated {quantity} to {value} at a \
                     trial iterate",
                    instance.name, port.name
                ),
            ));
        }

        /// [`note_non_finite_output`] for an output's partial with respect to
        /// one named control input.
        #[inline]
        fn note_skipped_partial(
            skipped: &mut Option<(String, String)>,
            instance: &crate::xspice::XspiceInstance,
            port: &crate::xspice::PortSpec,
            control_port: &str,
            partial: Value,
        ) {
            note_non_finite_output(
                skipped,
                instance,
                port,
                &format!("its derivative with respect to input '{control_port}'"),
                partial,
            );
        }

        fn stamp_current_output_port(
            stamp: XspiceOutputStamp<'_, '_>,
            pos: usize,
            neg: usize,
            conductance: Value,
            current: Value,
        ) {
            let XspiceOutputStamp {
                matrix,
                rhs,
                instance,
                port,
                num_nodes,
                skipped,
            } = stamp;
            let mut equivalent_current = current;
            for (control_port, partial) in instance.output_input_partials(&port.name) {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                equivalent_current -= partial * instance.analog_input_value(&control_port);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_current_control_partial(
                        matrix,
                        pos,
                        neg,
                        control_connection,
                        partial,
                        num_nodes,
                    );
                }
            }
            for (control_port, index, partial) in instance.output_input_vector_partials(&port.name)
            {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                equivalent_current -=
                    partial * instance.analog_vector_input_value(&control_port, index);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_current_control_vector_partial(
                        matrix,
                        pos,
                        neg,
                        control_connection,
                        index,
                        partial,
                        num_nodes,
                    );
                }
            }
            let self_conductance = current_output_self_conductance(port, conductance);
            if !equivalent_current.is_finite() || !self_conductance.is_finite() {
                note_non_finite_output(
                    skipped,
                    instance,
                    port,
                    if self_conductance.is_finite() {
                        "its current"
                    } else {
                        "its self-conductance"
                    },
                    if self_conductance.is_finite() {
                        equivalent_current
                    } else {
                        self_conductance
                    },
                );
                return;
            }
            stamp_current_output_source(
                matrix,
                rhs,
                pos,
                neg,
                self_conductance,
                equivalent_current,
            );
        }

        fn stamp_current_vector_output_port(
            stamp: XspiceOutputStamp<'_, '_>,
            output_index: usize,
            pos: usize,
            neg: usize,
            conductance: Value,
            current: Value,
        ) {
            let XspiceOutputStamp {
                matrix,
                rhs,
                instance,
                port,
                num_nodes,
                skipped,
            } = stamp;
            let mut equivalent_current = current;
            for (control_port, partial) in
                instance.output_vector_input_partials(&port.name, output_index)
            {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                equivalent_current -= partial * instance.analog_input_value(&control_port);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_current_control_partial(
                        matrix,
                        pos,
                        neg,
                        control_connection,
                        partial,
                        num_nodes,
                    );
                }
            }
            for (control_port, index, partial) in
                instance.output_vector_input_vector_partials(&port.name, output_index)
            {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                equivalent_current -=
                    partial * instance.analog_vector_input_value(&control_port, index);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_current_control_vector_partial(
                        matrix,
                        pos,
                        neg,
                        control_connection,
                        index,
                        partial,
                        num_nodes,
                    );
                }
            }
            let self_conductance = current_output_self_conductance(port, conductance);
            if !equivalent_current.is_finite() || !self_conductance.is_finite() {
                note_non_finite_output(
                    skipped,
                    instance,
                    port,
                    if self_conductance.is_finite() {
                        "its current"
                    } else {
                        "its self-conductance"
                    },
                    if self_conductance.is_finite() {
                        equivalent_current
                    } else {
                        self_conductance
                    },
                );
                return;
            }
            stamp_current_output_source(
                matrix,
                rhs,
                pos,
                neg,
                self_conductance,
                equivalent_current,
            );
        }

        #[inline]
        fn stamp_voltage_output_branch(
            matrix: &mut StaticMatrix,
            rhs: &mut [Value],
            branch_ordinal: usize,
            pos: usize,
            neg: usize,
            value: Value,
            num_nodes: usize,
        ) {
            let br_mna = num_nodes + branch_ordinal;
            let br = br_mna - 1;
            if br >= rhs.len() {
                log::debug!(
                    "Code-model branch row {} outside RHS size {}",
                    br,
                    rhs.len()
                );
                return;
            }
            if pos > 0 {
                let pos_row = pos - 1;
                add_matrix_if_present(matrix, br, pos_row, 1.0);
                add_matrix_if_present(matrix, pos_row, br, 1.0);
            }
            if neg > 0 {
                let neg_row = neg - 1;
                add_matrix_if_present(matrix, br, neg_row, -1.0);
                add_matrix_if_present(matrix, neg_row, br, -1.0);
            }
            add_rhs_if_present(rhs, br, value);
        }

        fn stamp_vector_voltage_output_branch(
            stamp: XspiceOutputStamp<'_, '_>,
            output_index: usize,
            branch_ordinal: usize,
            pos: usize,
            neg: usize,
            value: Value,
        ) {
            let XspiceOutputStamp {
                matrix,
                rhs,
                instance,
                port,
                num_nodes,
                skipped,
            } = stamp;
            let br_mna = num_nodes + branch_ordinal;
            let br = br_mna - 1;
            if br >= rhs.len() {
                log::debug!(
                    "Code-model branch row {} outside RHS size {}",
                    br,
                    rhs.len()
                );
                return;
            }

            let mut branch_rhs = value;
            for (control_port, partial) in
                instance.output_vector_input_partials(&port.name, output_index)
            {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                branch_rhs -= partial * instance.analog_input_value(&control_port);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_voltage_control_partial(
                        matrix,
                        br,
                        control_connection,
                        partial,
                        num_nodes,
                    );
                }
            }
            for (control_port, index, partial) in
                instance.output_vector_input_vector_partials(&port.name, output_index)
            {
                if !partial.is_finite() {
                    note_skipped_partial(skipped, instance, port, &control_port, partial);
                    continue;
                }
                branch_rhs -= partial * instance.analog_vector_input_value(&control_port, index);
                if let Some(control_connection) = instance.connection(&control_port) {
                    stamp_voltage_control_vector_partial(
                        matrix,
                        br,
                        control_connection,
                        index,
                        partial,
                        num_nodes,
                    );
                }
            }

            if !branch_rhs.is_finite() {
                note_non_finite_output(skipped, instance, port, "its voltage", branch_rhs);
                return;
            }
            stamp_voltage_output_branch(
                matrix,
                rhs,
                branch_ordinal,
                pos,
                neg,
                branch_rhs,
                num_nodes,
            );
        }

        let mut skipped_partial: Option<(String, String)> = None;
        let skipped = &mut skipped_partial;
        // Only an instance with an analog connection or port can contribute a
        // term; on a gate-level design the rest are thousands of gates the
        // walk below would visit to find nothing. Skipping them leaves every
        // other instance's additions in the same order.
        self.ensure_xspice_event_dispatch();
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch");
        #[cfg(debug_assertions)]
        for instance in &self.xspice_instances {
            debug_assert!(
                instance.has_analog_stamp_surface() || !instance.has_deferred_contributions(),
                "code-model instance '{}' has no analog terminal but queued explicit stamps",
                instance.name
            );
        }
        for &index in dispatch.analog_stamp_instances() {
            let slot = &mut self.xspice_instances[index as usize];
            let instance = &**slot;
            for (pos, neg, branch_ordinal) in instance.current_probe_branches() {
                stamp_current_probe(matrix, pos, neg, branch_ordinal, num_nodes);
            }

            let ports = instance.ports();
            // Get contributions from each output port
            for (port_idx, connection) in instance.connections().iter().enumerate() {
                if instance.has_analog_vector_contributions(port_idx) {
                    let Some(port) = ports.get(port_idx) else {
                        continue;
                    };
                    match connection {
                        crate::xspice::PortConnection::AnalogVector(nodes) => {
                            for (index, node) in nodes.iter().copied().enumerate() {
                                let (conductance, current) =
                                    instance.analog_vector_contribution_at(port_idx, index);
                                if !current.is_finite() || !conductance.is_finite() {
                                    let (quantity, value) = if current.is_finite() {
                                        ("its conductance", conductance)
                                    } else {
                                        ("its value", current)
                                    };
                                    note_non_finite_output(
                                        skipped, instance, port, quantity, value,
                                    );
                                    continue;
                                }
                                match port.default_type {
                                    crate::xspice::PortType::Voltage
                                    | crate::xspice::PortType::DifferentialVoltage
                                    | crate::xspice::PortType::Hybrid
                                    | crate::xspice::PortType::DifferentialHybrid => {
                                        if let Some(branch_ordinal) =
                                            instance.branch_vector_output_ordinal(port_idx, index)
                                        {
                                            stamp_vector_voltage_output_branch(
                                                XspiceOutputStamp {
                                                    matrix,
                                                    rhs,
                                                    instance,
                                                    port,
                                                    num_nodes,
                                                    skipped,
                                                },
                                                index,
                                                branch_ordinal,
                                                node,
                                                0,
                                                current,
                                            );
                                        }
                                    }
                                    crate::xspice::PortType::Current
                                    | crate::xspice::PortType::DifferentialCurrent
                                    | crate::xspice::PortType::Conductance
                                    | crate::xspice::PortType::DifferentialConductance => {
                                        stamp_current_vector_output_port(
                                            XspiceOutputStamp {
                                                matrix,
                                                rhs,
                                                instance,
                                                port,
                                                num_nodes,
                                                skipped,
                                            },
                                            index,
                                            node,
                                            0,
                                            conductance,
                                            current,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                            for (index, element) in elements.iter().enumerate() {
                                let (conductance, current) =
                                    instance.analog_vector_contribution_at(port_idx, index);
                                if !current.is_finite() || !conductance.is_finite() {
                                    let (quantity, value) = if current.is_finite() {
                                        ("its conductance", conductance)
                                    } else {
                                        ("its value", current)
                                    };
                                    note_non_finite_output(
                                        skipped, instance, port, quantity, value,
                                    );
                                    continue;
                                }
                                match element {
                                    crate::xspice::AnalogInputConnection::Node(node) => {
                                        match element.output_type(port.default_type) {
                                            crate::xspice::PortType::Voltage
                                            | crate::xspice::PortType::DifferentialVoltage
                                            | crate::xspice::PortType::Hybrid
                                            | crate::xspice::PortType::DifferentialHybrid => {
                                                if let Some(branch_ordinal) = instance
                                                    .branch_vector_output_ordinal(port_idx, index)
                                                {
                                                    stamp_vector_voltage_output_branch(
                                                        XspiceOutputStamp {
                                                            matrix,
                                                            rhs,
                                                            instance,
                                                            port,
                                                            num_nodes,
                                                            skipped,
                                                        },
                                                        index,
                                                        branch_ordinal,
                                                        *node,
                                                        0,
                                                        current,
                                                    );
                                                }
                                            }
                                            crate::xspice::PortType::Current
                                            | crate::xspice::PortType::DifferentialCurrent
                                            | crate::xspice::PortType::Conductance
                                            | crate::xspice::PortType::DifferentialConductance => {
                                                stamp_current_vector_output_port(
                                                    XspiceOutputStamp {
                                                        matrix,
                                                        rhs,
                                                        instance,
                                                        port,
                                                        num_nodes,
                                                        skipped,
                                                    },
                                                    index,
                                                    *node,
                                                    0,
                                                    conductance,
                                                    current,
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                    crate::xspice::AnalogInputConnection::Differential(
                                        pos,
                                        neg,
                                    )
                                    | crate::xspice::AnalogInputConnection::VoltageOutput {
                                        pos,
                                        neg,
                                    }
                                    | crate::xspice::AnalogInputConnection::Hybrid {
                                        pos,
                                        neg,
                                        ..
                                    } => match element.output_type(port.default_type) {
                                        crate::xspice::PortType::Voltage
                                        | crate::xspice::PortType::DifferentialVoltage
                                        | crate::xspice::PortType::Hybrid
                                        | crate::xspice::PortType::DifferentialHybrid => {
                                            if let Some(branch_ordinal) = instance
                                                .branch_vector_output_ordinal(port_idx, index)
                                            {
                                                stamp_vector_voltage_output_branch(
                                                    XspiceOutputStamp {
                                                        matrix,
                                                        rhs,
                                                        instance,
                                                        port,
                                                        num_nodes,
                                                        skipped,
                                                    },
                                                    index,
                                                    branch_ordinal,
                                                    *pos,
                                                    *neg,
                                                    current,
                                                );
                                            }
                                        }
                                        crate::xspice::PortType::Current
                                        | crate::xspice::PortType::DifferentialCurrent
                                        | crate::xspice::PortType::Conductance
                                        | crate::xspice::PortType::DifferentialConductance => {
                                            stamp_current_vector_output_port(
                                                XspiceOutputStamp {
                                                    matrix,
                                                    rhs,
                                                    instance,
                                                    port,
                                                    num_nodes,
                                                    skipped,
                                                },
                                                index,
                                                *pos,
                                                *neg,
                                                conductance,
                                                current,
                                            );
                                        }
                                        _ => {}
                                    },
                                    crate::xspice::AnalogInputConnection::CurrentOutput {
                                        pos,
                                        neg,
                                    } => {
                                        stamp_current_vector_output_port(
                                            XspiceOutputStamp {
                                                matrix,
                                                rhs,
                                                instance,
                                                port,
                                                num_nodes,
                                                skipped,
                                            },
                                            index,
                                            *pos,
                                            *neg,
                                            conductance,
                                            current,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if let Some((conductance, current)) = instance.get_analog_contribution(port_idx) {
                    let Some(port) = ports.get(port_idx) else {
                        continue;
                    };
                    // One place for every output shape below — current output,
                    // voltage branch, legacy nodal: the value the model just
                    // published is what all of them stamp.
                    if !current.is_finite() || !conductance.is_finite() {
                        let (quantity, value) = if current.is_finite() {
                            ("its conductance", conductance)
                        } else {
                            ("its value", current)
                        };
                        note_non_finite_output(skipped, instance, port, quantity, value);
                        continue;
                    }
                    if let crate::xspice::PortConnection::CurrentOutput { pos, neg } = connection {
                        stamp_current_output_port(
                            XspiceOutputStamp {
                                matrix,
                                rhs,
                                instance,
                                port,
                                num_nodes,
                                skipped,
                            },
                            *pos,
                            *neg,
                            conductance,
                            current,
                        );
                        continue;
                    }
                    match connection.output_type(port.default_type) {
                        crate::xspice::PortType::Voltage
                        | crate::xspice::PortType::DifferentialVoltage
                        | crate::xspice::PortType::Hybrid
                        | crate::xspice::PortType::DifferentialHybrid => {
                            if let Some(branch_ordinal) = instance.branch_ordinal_at(port_idx) {
                                let br_mna = num_nodes + branch_ordinal;
                                let br = br_mna - 1;
                                if br >= rhs.len() {
                                    log::debug!(
                                        "Code-model branch row {} outside RHS size {}",
                                        br,
                                        rhs.len()
                                    );
                                    continue;
                                }
                                if instance.voltage_output_released(&port.name) {
                                    // The switch opens. Keep the branch unknown
                                    // and enforce zero current instead of V(out).
                                    add_matrix_if_present(matrix, br, br, 1.0);
                                    continue;
                                }
                                let mut branch_rhs = current;
                                for (control_port, partial) in
                                    instance.output_input_partials(&port.name)
                                {
                                    if !partial.is_finite() {
                                        note_skipped_partial(
                                            skipped,
                                            instance,
                                            port,
                                            &control_port,
                                            partial,
                                        );
                                        continue;
                                    }
                                    branch_rhs -=
                                        partial * instance.analog_input_value(&control_port);
                                    if let Some(control_connection) =
                                        instance.connection(&control_port)
                                    {
                                        stamp_voltage_control_partial(
                                            matrix,
                                            br,
                                            control_connection,
                                            partial,
                                            num_nodes,
                                        );
                                    }
                                }
                                for (control_port, index, partial) in
                                    instance.output_input_vector_partials(&port.name)
                                {
                                    if !partial.is_finite() {
                                        note_skipped_partial(
                                            skipped,
                                            instance,
                                            port,
                                            &control_port,
                                            partial,
                                        );
                                        continue;
                                    }
                                    branch_rhs -= partial
                                        * instance.analog_vector_input_value(&control_port, index);
                                    if let Some(control_connection) =
                                        instance.connection(&control_port)
                                    {
                                        stamp_voltage_control_vector_partial(
                                            matrix,
                                            br,
                                            control_connection,
                                            index,
                                            partial,
                                            num_nodes,
                                        );
                                    }
                                }
                                if !branch_rhs.is_finite() {
                                    note_non_finite_output(
                                        skipped,
                                        instance,
                                        port,
                                        "its linearized voltage",
                                        branch_rhs,
                                    );
                                    continue;
                                }
                                match connection {
                                    crate::xspice::PortConnection::Analog(node) => {
                                        if *node > 0 {
                                            let node_row = *node - 1;
                                            add_matrix_if_present(matrix, br, node_row, 1.0);
                                            add_matrix_if_present(matrix, node_row, br, 1.0);
                                        }
                                        add_rhs_if_present(rhs, br, branch_rhs);
                                    }
                                    crate::xspice::PortConnection::Differential(pos, neg)
                                    | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                                        if *pos > 0 {
                                            let pos_row = *pos - 1;
                                            add_matrix_if_present(matrix, br, pos_row, 1.0);
                                            add_matrix_if_present(matrix, pos_row, br, 1.0);
                                        }
                                        if *neg > 0 {
                                            let neg_row = *neg - 1;
                                            add_matrix_if_present(matrix, br, neg_row, -1.0);
                                            add_matrix_if_present(matrix, neg_row, br, -1.0);
                                        }
                                        add_rhs_if_present(rhs, br, branch_rhs);
                                    }
                                    crate::xspice::PortConnection::Hybrid { pos, neg, .. } => {
                                        stamp_voltage_output_branch(
                                            matrix,
                                            rhs,
                                            branch_ordinal,
                                            *pos,
                                            *neg,
                                            branch_rhs,
                                            num_nodes,
                                        );
                                    }
                                    _ => {
                                        stamp_legacy_nodal_output(
                                            matrix,
                                            rhs,
                                            connection,
                                            conductance,
                                            current,
                                        );
                                    }
                                }
                            } else {
                                // Fallback for misconfigured instances: preserve behavior.
                                stamp_legacy_nodal_output(
                                    matrix,
                                    rhs,
                                    connection,
                                    conductance,
                                    current,
                                );
                            }
                        }
                        crate::xspice::PortType::Current
                        | crate::xspice::PortType::DifferentialCurrent
                        | crate::xspice::PortType::Conductance
                        | crate::xspice::PortType::DifferentialConductance => {
                            let (pos, neg) = match connection {
                                crate::xspice::PortConnection::Analog(node) => (*node, 0),
                                crate::xspice::PortConnection::Differential(pos, neg)
                                | crate::xspice::PortConnection::VoltageOutput { pos, neg } => {
                                    (*pos, *neg)
                                }
                                _ => continue,
                            };
                            stamp_current_output_port(
                                XspiceOutputStamp {
                                    matrix,
                                    rhs,
                                    instance,
                                    port,
                                    num_nodes,
                                    skipped,
                                },
                                pos,
                                neg,
                                conductance,
                                current,
                            );
                        }
                        _ => {}
                    }
                }
            }

            // Drain any explicit matrix/RHS stamps queued by the code model.
            // The condition is the last read through the shared view, so the
            // mutable view below is free to copy — and only does so for an
            // instance that queued something.
            if instance.has_deferred_contributions() {
                let instance = slot.make_mut();
                for (row, col, value) in instance.take_deferred_stamps() {
                    add_matrix_if_present(matrix, row, col, value);
                }
                for (node, value) in instance.take_deferred_rhs() {
                    add_rhs_if_present(rhs, node, value);
                }
            }
        }
        match skipped_partial {
            Some((instance, detail)) => {
                Err(crate::device::StampError::nonfinite_trial(instance, detail))
            }
            None => Ok(()),
        }
    }

    /// Stamp each code model that declares itself memoryless as its
    /// linearization at the zero solution, for the operating point's linear
    /// presolve. Such a model's output currents are a function of its present
    /// inputs alone, so about the zero solution it is the affine source
    /// Newton's first step from zero would see. Left out, an amplifier built
    /// from code models seeds Newton with its inputs biased and its output at
    /// zero, deep in its limiter where its gain and its feedback are gone.
    ///
    /// A constant-current or constant-resistance load's setpoint node is
    /// held by its own source, so at rest it stands at that source's DC
    /// value: the load enters as its law at zero volts, not as a load set to
    /// nothing, and a node it alone holds up is not seeded through the
    /// presolve's floor alone. Either law has one solution on any supply, so
    /// the guess moves no answer. A constant-power load stays out: on a
    /// supply it has a collapsed solution below its knee as well as the one
    /// at full voltage that QSPICE's operating point finds, and its knee
    /// would pull the guess onto the collapsed one.
    pub(crate) fn stamp_memoryless_xspice_at_rest(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        let mut rest = vec![0.0; rhs.len()];
        let sources = &self.voltage_sources;
        let single_solution = |load: &&crate::circuit::ElectronicLoadTerminals| {
            matches!(
                load.law.mode,
                crate::device::electronic_load::LoadMode::ConstantCurrent
                    | crate::device::electronic_load::LoadMode::ConstantResistance
            )
        };
        for load in self.electronic_loads.iter().filter(single_solution) {
            let held = (0..sources.names.len()).find(|&index| {
                sources.node_pos[index] == load.setpoint && sources.node_neg[index] == 0
            });
            if let (Some(index), Some(slot)) = (
                held,
                load.setpoint
                    .checked_sub(1)
                    .and_then(|row| rest.get_mut(row)),
            ) {
                *slot = sources.dc_values[index];
            }
        }
        for slot in &self.xspice_instances {
            if slot.memoryless_sampling_refusal().is_some() {
                continue;
            }
            let mut probe = crate::xspice::XspiceInstance::clone(slot);
            let Ok(currents) = probe.sample_memoryless_currents(&rest, 0.0) else {
                continue;
            };
            for output in currents {
                let finite = output.current.is_finite()
                    && output
                        .partials
                        .iter()
                        .all(|(_, partial)| partial.is_finite());
                if !finite {
                    continue;
                }
                // The current leaves `pos` and enters `neg`; its
                // linearization about the rest point is the current there
                // less the partials times that point.
                let current = output.current
                    - output
                        .partials
                        .iter()
                        .map(|&(column, partial)| {
                            partial * rest.get(column).copied().unwrap_or(0.0)
                        })
                        .sum::<Value>();
                for (node, sign) in [(output.pos, 1.0), (output.neg, -1.0)] {
                    let Some(row) = node.checked_sub(1) else {
                        continue;
                    };
                    for &(column, partial) in &output.partials {
                        if matrix.get_index(row, column).is_some() {
                            matrix.add(row, column, sign * partial);
                        }
                    }
                    if let Some(entry) = rhs.get_mut(row) {
                        *entry -= sign * current;
                    }
                }
            }
        }
    }

    /// Add the static-only residual retained by the last accepted XSPICE
    /// evaluation to a probe RHS.  Applying queued stamps directly to the
    /// residual avoids rebuilding matrix topology for every accepted step.
    pub(crate) fn stamp_xspice_static_residual(&mut self, solution: &[Value], rhs: &mut [Value]) {
        self.xspice_instances.debug_assert_rest_is_settled();
        let mut from = 0;
        while let Some(index) = self.xspice_instances.next_written(from) {
            from = index + 1;
            if !self.xspice_instances[index].has_static_deferred_contributions() {
                continue;
            }
            let instance = self.xspice_instances[index].make_mut();
            for (row, col, value) in instance.take_static_deferred_stamps() {
                if let (Some(rhs_value), Some(solution_value)) =
                    (rhs.get_mut(row), solution.get(col))
                {
                    // The probe residual is A*x-b.  Subtracting the static
                    // contribution from b therefore adds it to the residual.
                    *rhs_value -= value * solution_value;
                }
            }
            for (node, value) in instance.take_static_deferred_rhs() {
                if let Some(entry) = rhs.get_mut(node) {
                    *entry += value;
                }
            }
        }
    }

    /// Accept current timestep for all XSPICE instances
    ///
    /// Called after a successful timestep to commit state changes.
    pub fn accept_xspice_timestep(&mut self) {
        // A gate the settle pass skipped carries the time and state its last
        // evaluation left, which the accept after that evaluation already
        // advanced, so only the instances written since are visited.
        self.xspice_instances.accept_timestep();
        // The candidate these were taken at is now the answer, so they are no
        // longer two iterates of anything.
        self.xspice_output_iterates.clear();
    }

    /// Project evaluated ideal XSPICE voltage outputs into the candidate
    /// solution vector after event-driven models settle. The returned writes
    /// restore the original candidate when replayed in reverse order.
    ///
    /// A port whose value is not finite refuses, naming the instance, the port
    /// and the value, rather than being skipped: skipping leaves the candidate
    /// holding the previous value for that node with no trace that the model
    /// asked for another, which is a solution the deck does not describe. It
    /// is classified the same way `stamp_xspice` classifies a non-finite
    /// output — a rejectable iterate for that instance — so a settle inside a
    /// Newton trial cuts the step; at acceptance, where there is no iterate
    /// left to reject, the caller's `?` ends the run.
    ///
    /// Writes already applied are still returned, so the caller's rollback
    /// restores the candidate whether this refuses or not.
    ///
    /// `accepted_time` says which point the refusal happened at: `Some(t)` on
    /// an acceptance path, where the solver has already committed to `t` and
    /// the run ends, and `None` inside a Newton trial, where the iterate can
    /// still be rejected. Both shipped callers are acceptance paths, and a
    /// message that calls the accepted point "a trial iterate" sends the
    /// reader looking for a step that was never cut.
    pub(crate) fn project_xspice_voltage_outputs(
        &mut self,
        solution: &mut [Value],
        num_nodes: usize,
        accepted_time: Option<Value>,
    ) -> (Vec<(usize, Value)>, Result<(), crate::device::StampError>) {
        let mut rollback = Vec::new();
        if num_nodes == 0 || solution.is_empty() {
            return (rollback, Ok(()));
        }

        let mut non_finite_output: Option<(String, String)> = None;
        let mut note_non_finite_output = |instance: &crate::xspice::XspiceInstance,
                                          port: &crate::xspice::PortSpec,
                                          value: Value| {
            if value.is_finite() || non_finite_output.is_some() {
                return;
            }
            let point = match accepted_time {
                Some(time) => format!("at the accepted point t={time:.16e}s"),
                None => "at a trial iterate".to_string(),
            };
            non_finite_output = Some((
                instance.name.clone(),
                format!(
                    "code-model instance '{}' output port '{}' evaluated to {value} {point}; it has \
                         no projection into the candidate solution",
                    instance.name, port.name
                ),
            ));
        };

        // An instance the matrix stamp has nothing to read from drives no
        // branch, so it has no voltage output to project.
        self.ensure_xspice_event_dispatch();
        let dispatch = self
            .scheduler
            .xspice_event_dispatch
            .as_ref()
            .expect("prepared event dispatch");
        #[cfg(debug_assertions)]
        for instance in &self.xspice_instances {
            debug_assert!(
                instance.has_analog_stamp_surface()
                    || (0..instance.connections().len())
                        .all(|port| instance.branch_ordinal_at(port).is_none()),
                "code-model instance '{}' drives a branch and has no analog terminal",
                instance.name
            );
        }
        for &index in dispatch.analog_stamp_instances() {
            let instance = &self.xspice_instances[index as usize];
            let ports = instance.ports();
            for (port_idx, connection) in instance.connections().iter().enumerate() {
                let Some(port) = ports.get(port_idx) else {
                    continue;
                };
                if port.is_vector {
                    if !instance.has_analog_vector_contributions(port_idx) {
                        continue;
                    }
                    match connection {
                        crate::xspice::PortConnection::AnalogVector(nodes) => {
                            for (index, node) in nodes.iter().copied().enumerate() {
                                if instance
                                    .branch_vector_output_ordinal(port_idx, index)
                                    .is_none()
                                {
                                    continue;
                                }
                                let (_, value) =
                                    instance.analog_vector_contribution_at(port_idx, index);
                                note_non_finite_output(instance, port, value);
                                project_voltage_pair(solution, node, 0, value, &mut rollback);
                            }
                        }
                        crate::xspice::PortConnection::TypedAnalogVector(elements) => {
                            for (index, element) in elements.iter().enumerate() {
                                if instance
                                    .branch_vector_output_ordinal(port_idx, index)
                                    .is_none()
                                {
                                    continue;
                                }
                                let (_, value) =
                                    instance.analog_vector_contribution_at(port_idx, index);
                                note_non_finite_output(instance, port, value);
                                match element {
                                    crate::xspice::AnalogInputConnection::Node(node) => {
                                        project_voltage_pair(
                                            solution,
                                            *node,
                                            0,
                                            value,
                                            &mut rollback,
                                        );
                                    }
                                    crate::xspice::AnalogInputConnection::Differential(
                                        pos,
                                        neg,
                                    )
                                    | crate::xspice::AnalogInputConnection::VoltageOutput {
                                        pos,
                                        neg,
                                    }
                                    | crate::xspice::AnalogInputConnection::Hybrid {
                                        pos,
                                        neg,
                                        ..
                                    } => {
                                        project_voltage_pair(
                                            solution,
                                            *pos,
                                            *neg,
                                            value,
                                            &mut rollback,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                if instance.branch_ordinal_at(port_idx).is_none()
                    || instance.voltage_output_released(&port.name)
                {
                    continue;
                }
                let Some((_, value)) = instance.get_analog_contribution(port_idx) else {
                    continue;
                };
                note_non_finite_output(instance, port, value);
                match connection {
                    crate::xspice::PortConnection::Analog(node) => {
                        project_voltage_pair(solution, *node, 0, value, &mut rollback);
                    }
                    crate::xspice::PortConnection::Differential(pos, neg)
                    | crate::xspice::PortConnection::VoltageOutput { pos, neg }
                    | crate::xspice::PortConnection::Hybrid { pos, neg, .. } => {
                        project_voltage_pair(solution, *pos, *neg, value, &mut rollback);
                    }
                    _ => {}
                }
            }
        }
        let refusal = match non_finite_output {
            Some((instance, detail)) => {
                Err(crate::device::StampError::nonfinite_trial(instance, detail))
            }
            None => Ok(()),
        };
        (rollback, refusal)
    }

    /// Prepare build-time generated Verilog-A devices for a transient timepoint.
    ///
    /// Refuses an interval the `ddt` companion rule cannot represent. Silently
    /// dropping the reactive term instead would leave every generated device
    /// stamping only its static branch at that step, which is a different
    /// circuit — and one whose native equivalents (a capacitor's `C/dt`
    /// companion) remain exact at the same interval.
    #[cfg(feature = "veriloga-builtins-base")]
    pub fn prepare_generated_veriloga_timepoint(
        &mut self,
        time: Value,
        dt: Value,
        coefficients: &crate::numerics::integration::CompanionCoefficients,
        dynamic_residual_scale: Value,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        let ddt_coefficients =
            crate::device::veriloga_builtins::GeneratedDdtCoefficients::from_companion_values_with_derivative_scale(
                    coefficients.coeff_g,
                    coefficients.coeff_v_n,
                    coefficients.coeff_v_n_minus_1,
                    coefficients.needs_two_history,
                    coefficients.coeff_i_n,
                    dt,
                )
            .map_err(|error| {
                format!("Verilog-A generated devices cannot advance to t={time:.16e}s: {error}")
            })?
            .scaled(dynamic_residual_scale);
        self.generated_veriloga_devices
            .set_timepoint(time, dt, ddt_coefficients);
        self.generated_veriloga_devices
            .set_analysis_step(initial_step, final_step);
        Ok(())
    }

    /// Seed every generated Verilog-A device's accepted state at a solved
    /// bias, as an operating point seeds it: each `ddt` holds its charge
    /// there with no companion current, and each limiter is anchored there.
    /// A shooting period starts from this state, so nothing a previous
    /// period or derivative probe accepted reaches the next. The evaluation
    /// is the operating point's initial step, so a value a model sets in
    /// `@(initial_step)` from its parameters holds through the period.
    ///
    /// The evaluation stamps into a one-entry sink: every write a generated
    /// model makes is position- or index-checked, so only its state is left.
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn seed_generated_veriloga_bias(
        &mut self,
        solution: &[Value],
    ) -> Result<(), String> {
        if self.generated_veriloga_devices.is_empty() {
            return Ok(());
        }
        let mut sink =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).map_err(|error| error.to_string())?;
        let mut sink_rhs = [0.0];
        let devices = &mut self.generated_veriloga_devices;
        devices.set_timepoint(
            0.0,
            0.0,
            crate::device::veriloga_builtins::GeneratedDdtCoefficients::inactive(),
        );
        devices.set_analysis_step(true, false);
        devices
            .stamp_all_with_task_recording(
                &mut sink,
                &mut sink_rhs,
                solution,
                self.num_nodes,
                crate::device::veriloga_builtins::GeneratedEvaluationRequest {
                    analysis: crate::device::veriloga_builtins::GeneratedAnalysisKind::Tran,
                    simparams: self.generated_simulation_parameters,
                    evaluation_mode:
                        crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
                },
                false,
            )
            .map_err(|error| error.to_string())?;
        devices.validate_state_acceptance()?;
        devices.apply_validated_state_acceptance();
        Ok(())
    }

    /// Seed every runtime Verilog-A device's accepted state at a solved bias,
    /// as a transient's t=0 point seeds it: the zero-interval evaluation
    /// stores each `ddt` operand's charge there with no companion current,
    /// and acceptance makes it the history the next step integrates from. A
    /// shooting period starts from this state, so nothing a previous period
    /// or derivative probe accepted reaches the next.
    #[cfg(feature = "veriloga")]
    pub(crate) fn seed_runtime_veriloga_bias(&mut self, solution: &[Value]) -> Result<(), String> {
        if self.veriloga_devices.is_empty() {
            return Ok(());
        }
        self.prepare_veriloga_timepoint(
            0.0,
            0.0,
            &crate::numerics::integration::CompanionCoefficients::backward_euler(),
            false,
            false,
        )?;
        self.evaluate_veriloga_timepoint(solution)?;
        self.veriloga_devices.validate_timestep_acceptance()?;
        self.veriloga_devices.apply_validated_timestep_acceptance();
        Ok(())
    }

    /// Re-evaluate generated Verilog-A devices at an exact accepted solution
    /// without disturbing the live Newton matrix. Static-probe evaluation
    /// recomputes DDT/IDT candidates, event-controlled variables, and terminal-
    /// current caches at that reported bias point while leaving the matrix and
    /// right-hand side used by Newton untouched.
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn evaluate_generated_veriloga_timepoint(
        &mut self,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<(), String> {
        let num_nodes = self.num_nodes;
        let request = crate::device::veriloga_builtins::GeneratedEvaluationRequest {
            analysis: crate::device::veriloga_builtins::GeneratedAnalysisKind::Tran,
            simparams: self.generated_simulation_parameters,
            evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        };
        // The Newton load that converged at this solution, with nothing
        // changing the instances since, already left what this probe would.
        if self
            .generated_veriloga_devices
            .holds_probe_evaluation(solution, num_nodes, request, true)
        {
            return Ok(());
        }
        matrix.with_probe_values(|probe, rhs| {
            self.generated_veriloga_devices
                .stamp_all_with_task_recording(probe, rhs, solution, num_nodes, request, true)
                .map_err(|error| error.to_string())
        })
    }

    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn veriloga_dc_terminal_identity(&self, node: NodeId) -> Result<String, String> {
        if node == 0 {
            return Ok("0".to_string());
        }
        let mut aliases = self
            .node_map
            .iter()
            .filter(|&(_name, &candidate)| candidate == node)
            .map(|(name, &_candidate)| name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        aliases.sort_unstable();
        aliases.dedup();
        if aliases.is_empty() {
            return Err(format!(
                "Verilog-A DC state references unknown circuit node ID {node}"
            ));
        }
        Ok(aliases.join("\u{1f}"))
    }

    #[cfg(feature = "veriloga")]
    fn runtime_veriloga_dc_state_key(
        &self,
        device: &crate::device::veriloga::VerilogADevice,
    ) -> Result<RuntimeVerilogADcStateKey, String> {
        let terminals = (0..device.num_terminals())
            .map(|terminal| self.veriloga_dc_terminal_identity(device.node_for_terminal(terminal)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(RuntimeVerilogADcStateKey {
            instance_name: device.name.to_ascii_lowercase(),
            model_name: device.model_name().to_string(),
            source_digest: device.source_digest().to_string(),
            terminals,
        })
    }

    #[cfg(feature = "veriloga-builtins-base")]
    fn generated_veriloga_dc_state_key(
        &self,
        device: &crate::device::veriloga_builtins::BuiltinVerilogAInstance,
        checkpoint: &crate::device::veriloga_builtins::GeneratedVerilogAInstanceCheckpoint,
    ) -> Result<GeneratedVerilogADcStateKey, String> {
        let descriptor = crate::device::veriloga_builtins::generated_veriloga_model_descriptor(
            checkpoint.model_name.as_str(),
        )
        .ok_or_else(|| {
            format!(
                "generated Verilog-A instance '{}' references unavailable model '{}'",
                checkpoint.instance_name, checkpoint.model_name
            )
        })?;
        let terminals = device
            .nodes
            .get(..descriptor.terminals.len())
            .ok_or_else(|| {
                format!(
                    "generated Verilog-A instance '{}' ({}) has {} node mappings for {} external terminals",
                    checkpoint.instance_name,
                    checkpoint.model_name,
                    device.nodes.len(),
                    descriptor.terminals.len()
                )
            })?
            .iter()
            .map(|&node| self.veriloga_dc_terminal_identity(node))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GeneratedVerilogADcStateKey {
            instance_name: checkpoint.instance_name.to_ascii_lowercase(),
            model_name: checkpoint.model_name.clone(),
            model_identity: checkpoint.model_identity.clone(),
            terminals,
        })
    }

    /// Capture accepted Verilog-A history after a public DC sweep point.
    /// Speculative DDT/IDT or event candidates make checkpoint capture fail,
    /// so this carrier can never accidentally retain a rejected Newton trial.
    pub(crate) fn capture_veriloga_dc_accepted_state(
        &self,
    ) -> Result<VerilogADcAcceptedStateCarrier, String> {
        let mut carrier = VerilogADcAcceptedStateCarrier::default();
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let _ = &mut carrier;

        #[cfg(feature = "veriloga")]
        {
            let checkpoints = self.veriloga_devices.checkpoint_states()?;
            if checkpoints.len() != self.veriloga_devices.len() {
                return Err("runtime Verilog-A DC state capture shape mismatch".to_string());
            }
            carrier.runtime = self
                .veriloga_devices
                .iter()
                .zip(checkpoints)
                .map(|(device, checkpoint)| {
                    Ok(RuntimeVerilogADcAcceptedState {
                        key: self.runtime_veriloga_dc_state_key(device)?,
                        checkpoint,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            carrier
                .runtime
                .sort_by(|left, right| left.key.cmp(&right.key));
            if carrier
                .runtime
                .windows(2)
                .any(|pair| pair[0].key == pair[1].key)
            {
                return Err(
                    "runtime Verilog-A DC state has duplicate case-insensitive instance identity"
                        .to_string(),
                );
            }
        }

        #[cfg(feature = "veriloga-builtins-base")]
        {
            let checkpoints = self
                .generated_veriloga_devices
                .accepted_checkpoint_states()?;
            if checkpoints.len() != self.generated_veriloga_devices.len() {
                return Err("generated Verilog-A DC state capture shape mismatch".to_string());
            }
            carrier.generated = self
                .generated_veriloga_devices
                .iter()
                .zip(checkpoints)
                .map(|(device, checkpoint)| {
                    Ok(GeneratedVerilogADcAcceptedState {
                        key: self.generated_veriloga_dc_state_key(device, &checkpoint)?,
                        checkpoint,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            carrier
                .generated
                .sort_by(|left, right| left.key.cmp(&right.key));
            if carrier
                .generated
                .windows(2)
                .any(|pair| pair[0].key == pair[1].key)
            {
                return Err(
                    "generated Verilog-A DC state has duplicate case-insensitive instance identity"
                        .to_string(),
                );
            }
        }

        #[cfg(feature = "veriloga")]
        {
            carrier.mixed = self.mixed_equilibrium_image()?;
        }

        Ok(carrier)
    }

    /// Install the held mixed-module equilibrium a DC sweep carried from its
    /// previous point, after this rebuilt circuit started digital execution.
    ///
    /// Returns the instance whose digital elaboration differs from the
    /// carried one, in which case this point keeps its fresh initialization.
    #[cfg(feature = "veriloga")]
    pub(crate) fn restore_mixed_dc_accepted_state(
        &mut self,
        carrier: &VerilogADcAcceptedStateCarrier,
    ) -> Result<Option<String>, String> {
        match &carrier.mixed {
            Some(image) => self.adopt_mixed_equilibrium_image(image),
            None => Ok(None),
        }
    }

    /// Restore accepted Verilog-A history into a freshly rebuilt DC circuit.
    ///
    /// Matching is independent of parameter values and raw node numbering,
    /// but exact over backend, case-folded instance name, model provenance,
    /// and semantic external-terminal topology.  The target backend validates
    /// every persistent-state shape before the first state is installed.
    pub(crate) fn restore_veriloga_dc_accepted_state(
        &mut self,
        _carrier: &VerilogADcAcceptedStateCarrier,
    ) -> Result<(), String> {
        #[cfg(feature = "veriloga")]
        let runtime = {
            let mut captured = _carrier
                .runtime
                .iter()
                .map(|state| (&state.key, &state.checkpoint))
                .collect::<BTreeMap<_, _>>();
            if captured.len() != _carrier.runtime.len() {
                return Err(
                    "runtime Verilog-A DC state carrier contains duplicate instance identity"
                        .to_string(),
                );
            }
            let mut normalized = Vec::with_capacity(self.veriloga_devices.len());
            for device in self.veriloga_devices.iter() {
                let key = self.runtime_veriloga_dc_state_key(device)?;
                let source = captured.remove(&key).ok_or_else(|| {
                    format!(
                        "runtime Verilog-A DC state has no matching accepted instance '{}'",
                        device.name
                    )
                })?;
                let target = device
                    .prepare_analysis_continuation(source)
                    .map_err(|error| error.to_string())?;
                normalized.push(target);
            }
            if let Some((key, _)) = captured.first_key_value() {
                return Err(format!(
                    "runtime Verilog-A DC state contains unmatched accepted instance '{}'",
                    key.instance_name
                ));
            }
            normalized
        };

        #[cfg(feature = "veriloga-builtins-base")]
        let generated = {
            let target_templates = self.generated_veriloga_devices.checkpoint_states();
            let mut captured = _carrier
                .generated
                .iter()
                .map(|state| (&state.key, &state.checkpoint))
                .collect::<BTreeMap<_, _>>();
            if captured.len() != _carrier.generated.len() {
                return Err(
                    "generated Verilog-A DC state carrier contains duplicate instance identity"
                        .to_string(),
                );
            }
            let mut normalized = Vec::with_capacity(target_templates.len());
            for (device, mut target) in self.generated_veriloga_devices.iter().zip(target_templates)
            {
                let key = self.generated_veriloga_dc_state_key(device, &target)?;
                let source = captured.remove(&key).ok_or_else(|| {
                    format!(
                        "generated Verilog-A DC state has no matching accepted instance '{}'",
                        target.instance_name
                    )
                })?;
                target.state.clone_from(&source.state);
                target
                    .terminal_currents
                    .clone_from(&source.terminal_currents);
                normalized.push(target);
            }
            if let Some((key, _)) = captured.first_key_value() {
                return Err(format!(
                    "generated Verilog-A DC state contains unmatched accepted instance '{}'",
                    key.instance_name
                ));
            }
            self.generated_veriloga_devices
                .validate_checkpoint_states(&normalized)?;
            normalized
        };

        // Generated context validation can still fail. Its collection restores
        // its own rollback image on error; install the prepared runtime devices
        // only after the generated restore succeeds. Runtime static activation
        // was refreshed on the staged devices and cannot fail during install.
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .restore_analysis_continuation_states(
                &generated,
                self.generated_simulation_parameters,
                self.num_nodes,
            )?;
        #[cfg(feature = "veriloga")]
        self.veriloga_devices
            .install_prepared_analysis_continuation(runtime);
        Ok(())
    }

    pub(crate) fn generated_veriloga_checkpoint_states(
        &self,
    ) -> Result<Vec<crate::device::veriloga_builtins::GeneratedVerilogAInstanceCheckpoint>, String>
    {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices.accepted_checkpoint_states()
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            Ok(Vec::new())
        }
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn runtime_veriloga_checkpoint_states(
        &self,
    ) -> Result<Vec<crate::device::veriloga::VerilogADeviceCheckpoint>, String> {
        self.veriloga_devices.checkpoint_states()
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn validate_runtime_veriloga_checkpoint_states(
        &self,
        states: &[crate::device::veriloga::VerilogADeviceCheckpoint],
    ) -> Result<(), String> {
        self.veriloga_devices.validate_checkpoint_states(states)
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn restore_runtime_veriloga_checkpoint_states(
        &mut self,
        states: &[crate::device::veriloga::VerilogADeviceCheckpoint],
    ) -> Result<(), String> {
        self.validate_runtime_veriloga_checkpoint_states(states)?;
        self.veriloga_devices.restore_checkpoint_states(states)?;
        // A resumed run records the checkpoint's point first. The devices hold
        // the variables as they were observed there. An evaluation could not
        // give them again: the state before that point is gone.
        self.read_veriloga_variables();
        Ok(())
    }

    pub(crate) fn restore_generated_veriloga_checkpoint_states(
        &mut self,
        states: &[crate::device::veriloga_builtins::GeneratedVerilogAInstanceCheckpoint],
    ) -> Result<(), String> {
        self.validate_generated_veriloga_checkpoint_states(states)?;

        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices
                .restore_checkpoint_states(states)
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            debug_assert!(states.is_empty());
            Ok(())
        }
    }

    pub(crate) fn validate_generated_veriloga_checkpoint_states(
        &self,
        states: &[crate::device::veriloga_builtins::GeneratedVerilogAInstanceCheckpoint],
    ) -> Result<(), String> {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices
                .validate_checkpoint_states(states)
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            if states.is_empty() {
                Ok(())
            } else {
                Err("this build cannot restore generated Verilog-A checkpoint state".to_string())
            }
        }
    }

    pub(crate) fn begin_veriloga_analysis(&mut self, analysis: u8) -> Result<(), String> {
        self.begin_veriloga_analysis_in_phase(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
        )
    }

    /// Start a fresh analysis across runtime, generated, and mixed models. Publish
    /// the staged collections only after every instance initializes, keeping
    /// the previous trajectory intact if any initializer fails.
    pub(crate) fn begin_veriloga_analysis_in_phase(
        &mut self,
        analysis: u8,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), String> {
        let _ = phase;
        if analysis > 4 {
            return Err(format!(
                "Verilog-A analysis must be 0=dc, 1=ac, 2=tran, 3=noise, or 4=ic, got {analysis}"
            ));
        }
        #[cfg(feature = "veriloga")]
        let mut runtime = self.veriloga_devices.clone();
        #[cfg(feature = "veriloga")]
        for device in runtime.iter_mut() {
            device
                .try_begin_analysis_in_phase(analysis, phase)
                .map_err(|error| {
                    format!(
                        "Verilog-A device '{}' analysis begin failed: {error}",
                        device.name
                    )
                })?;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        let generated = {
            use crate::device::veriloga_builtins::GeneratedAnalysisKind;
            let kind = match analysis {
                0 => GeneratedAnalysisKind::Dc,
                1 => GeneratedAnalysisKind::Ac,
                2 => GeneratedAnalysisKind::Tran,
                3 => GeneratedAnalysisKind::Noise,
                4 => GeneratedAnalysisKind::Ic,
                _ => unreachable!("validated Verilog-A analysis"),
            };
            let mut generated = self.generated_veriloga_devices.clone();
            generated.set_analysis_phase(phase);
            generated
                .begin_analysis(kind, self.generated_simulation_parameters, self.num_nodes)
                .map_err(|error| format!("generated Verilog-A analysis begin failed: {error}"))?;
            generated
        };
        #[cfg(feature = "veriloga")]
        {
            let mut mixed = self.mixed_signal_hosts.clone();
            // A fresh analysis forgets each instance's candidate ledger, and
            // for an enrolled instance the ledger is parked on the scheduler
            // between trials — so the instances are lent the live ones for the
            // length of this loop and `begin_analog_analysis_in_phase`'s own
            // `clear` reaches the facts rather than the place-holder the last
            // trial's bracket swapped back. Without it a second analysis on one
            // circuit — an `.op` before a `.tran`, the next sweep point — opens
            // a trial at a candidate time the previous analysis still keys, and
            // dates its first crossings at the endpoint on the strength of a
            // write that happened in a run that is over.
            self.with_candidate_ledgers(&mut mixed, |mixed| {
                for host in mixed.iter_mut() {
                    host.begin_analog_analysis_in_phase(analysis, phase)
                        .map_err(|error| {
                            format!(
                                "mixed Verilog-AMS instance '{}' analysis begin failed: {error}",
                                host.instance_name()
                            )
                        })?;
                }
                Ok::<(), String>(())
            })?;
            self.veriloga_devices = runtime;
            self.mixed_signal_hosts = mixed;
            self.scheduler.mixed_digital_coordinator = self
                .scheduler
                .mixed_digital_coordinator
                .as_ref()
                .map(|digital| digital.fresh());
            self.scheduler.clear_equilibrium_commit();
        }
        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices = generated;
        }
        Ok(())
    }

    /// Begin a fresh DC analysis for every Verilog-A instance.
    pub(crate) fn begin_veriloga_dc_analysis(&mut self) -> Result<(), String> {
        self.begin_veriloga_equilibrium_analysis(0)
    }

    /// Change a solver phase without starting a new analysis or resetting state.
    pub(crate) fn set_veriloga_analysis_phase(
        &mut self,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), String> {
        let _ = phase;
        #[cfg(feature = "veriloga")]
        {
            // A guard refresh can fail. Publish the phase for all instances
            // together so the caller can recover without a partly switched
            // circuit, including mixed hosts' solver-input copies.
            let mut devices = self.veriloga_devices.clone();
            let mut hosts = self.mixed_signal_hosts.clone();
            for device in devices.iter_mut() {
                device.try_set_analysis_phase(phase).map_err(|error| {
                    format!(
                        "Verilog-A device '{}' analysis phase setup failed: {error}",
                        device.name
                    )
                })?;
            }
            for host in &mut hosts {
                host.set_analog_analysis_phase(phase).map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{}' analysis phase setup failed: {error}",
                        host.instance_name()
                    )
                })?;
            }
            self.veriloga_devices = devices;
            self.mixed_signal_hosts = hosts;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices.set_analysis_phase(phase);
        Ok(())
    }

    /// Begin an equilibrium analysis whose equations are solved by the DC
    /// operating-point machinery but whose physical Verilog-A analysis is
    /// DC, AC, noise, or forced initial-condition evaluation.
    pub(crate) fn begin_veriloga_equilibrium_analysis(
        &mut self,
        analysis: u8,
    ) -> Result<(), String> {
        if !matches!(analysis, 0 | 1 | 3 | 4) {
            return Err(format!(
                "equilibrium Verilog-A analysis must be 0=dc, 1=ac, 3=noise, or 4=ic, got {analysis}"
            ));
        }
        self.begin_veriloga_analysis_in_phase(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
        )?;
        self.set_veriloga_equilibrium_analysis_override(analysis);
        Ok(())
    }

    /// Configure a rebuilt analysis point without running declaration or
    /// analog initial programs. Accepted state is installed immediately after.
    pub(crate) fn prepare_veriloga_analysis_continuation(
        &mut self,
        analysis: u8,
    ) -> Result<(), String> {
        self.prepare_veriloga_equilibrium_analysis_point(analysis, false, false)?;
        self.set_veriloga_equilibrium_analysis_override(analysis);
        Ok(())
    }

    fn set_veriloga_equilibrium_analysis_override(&mut self, analysis: u8) {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            let generated_analysis = match analysis {
                0 => crate::device::veriloga_builtins::GeneratedAnalysisKind::Dc,
                1 => crate::device::veriloga_builtins::GeneratedAnalysisKind::Ac,
                3 => crate::device::veriloga_builtins::GeneratedAnalysisKind::Noise,
                4 => crate::device::veriloga_builtins::GeneratedAnalysisKind::Ic,
                _ => unreachable!("validated equilibrium analysis"),
            };
            self.generated_veriloga_devices
                .set_operating_point_analysis_override(Some(generated_analysis));
        }
        let _ = analysis;
    }

    /// Prepare one public DC operating point. DC sweeps keep time fixed at
    /// zero, use inactive integration, and expose lifecycle flags only on
    /// public points (never on solver-owned continuation points).
    pub(crate) fn prepare_veriloga_dc_analysis_point(
        &mut self,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        self.prepare_veriloga_equilibrium_analysis_point(0, initial_step, final_step)
    }

    /// Prepare one point of a DC-assembled equilibrium solve while preserving
    /// the physical DC/AC/noise identity visible to Verilog-A predicates.
    pub(crate) fn prepare_veriloga_equilibrium_analysis_point(
        &mut self,
        analysis: u8,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        self.prepare_veriloga_analysis_point(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
            initial_step,
            final_step,
        )
    }

    fn prepare_veriloga_analysis_point(
        &mut self,
        analysis: u8,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        if !matches!(analysis, 0 | 1 | 3 | 4) {
            return Err(format!(
                "equilibrium Verilog-A analysis must be 0=dc, 1=ac, 3=noise, or 4=ic, got {analysis}"
            ));
        }
        // Both arguments remain part of the lifecycle contract even in a
        // feature-minimal build where neither Verilog-A backend is compiled.
        let _ = (phase, initial_step, final_step);
        // A frozen-time point evaluates at the circuit's point time: zero at
        // the operating point, the state's time around a transient state.
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let time = self.veriloga_point_time;
        #[cfg(feature = "veriloga")]
        self.veriloga_devices.set_analysis_point(
            analysis,
            phase,
            time,
            initial_step,
            final_step,
        )?;
        #[cfg(feature = "veriloga")]
        for host in &mut self.mixed_signal_hosts {
            host.set_analysis_point(analysis, phase, time, initial_step, final_step)
                .map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{}' analysis point setup failed: {error}",
                        host.instance_name()
                    )
                })?;
        }

        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices.set_analysis_phase(phase);
            self.generated_veriloga_devices.set_timepoint(
                time,
                0.0,
                crate::device::veriloga_builtins::GeneratedDdtCoefficients::inactive(),
            );
            self.generated_veriloga_devices
                .set_analysis_step(initial_step, final_step);
        }
        Ok(())
    }

    /// Finish an AC/noise equilibrium operating point before frequency-domain
    /// work begins. The accepted state remains committed, while lifecycle
    /// flags and the generated-model DC-stamp analysis override are cleared.
    pub(crate) fn finish_veriloga_equilibrium_operating_point(
        &mut self,
        analysis: u8,
    ) -> Result<(), String> {
        self.prepare_veriloga_analysis_point(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            false,
            false,
        )?;
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .set_operating_point_analysis_override(None);
        Ok(())
    }

    /// Prepare one frequency-domain AC/noise point. The operating-point
    /// initial state is already accepted before a sweep reaches this surface,
    /// so frequency points can expose only the final boundary.
    pub(crate) fn prepare_veriloga_frequency_analysis_point(
        &mut self,
        analysis: u8,
        final_step: bool,
    ) -> Result<(), String> {
        if !matches!(analysis, 1 | 3) {
            return Err(format!(
                "frequency-domain Verilog-A analysis must be 1=ac or 3=noise, got {analysis}"
            ));
        }
        self.prepare_veriloga_analysis_point(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            false,
            final_step,
        )
    }

    /// Atomically accept the exact public analysis point across both
    /// runtime-compiled and build-time generated Verilog-A instances.
    /// Validation completes for every instance before the first mutation.
    pub(crate) fn accept_veriloga_analysis_point(&mut self) -> Result<(), String> {
        self.validate_nonmixed_model_acceptance()?;

        #[cfg(feature = "veriloga")]
        self.veriloga_devices.apply_validated_timestep_acceptance();
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .apply_validated_state_acceptance();
        Ok(())
    }

    /// Evaluate every runtime-compiled Verilog-A device against one final
    /// solver solution without adding another matrix/RHS contribution. This
    /// refreshes ordered assignments and speculative state immediately before
    /// the timepoint is accepted.
    ///
    /// The module variables the deck reads of an instance are read here too,
    /// from this evaluation: the one at the accepted point, with its `ddt`
    /// history as the step integrated it, before acceptance moves it on.
    #[cfg(feature = "veriloga")]
    pub(crate) fn evaluate_veriloga_timepoint(&mut self, solution: &[Value]) -> Result<(), String> {
        self.veriloga_devices
            .evaluate_at(solution)
            .map_err(|(name, error)| {
                format!("Verilog-A device '{name}' final timepoint evaluation failed: {error}")
            })?;
        self.observe_veriloga_variables()
    }

    /// A step's solve begins: no balance of it has been solved, so none holds
    /// a charge the step could keep.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn forget_solved_module_charges(&mut self) {
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices.forget_solved_charges();
        #[cfg(feature = "veriloga")]
        {
            for device in self.veriloga_devices.iter_charged_mut() {
                device.forget_solved_charges();
            }
            for host in &mut self.mixed_signal_hosts {
                host.forget_solved_charges();
            }
        }
    }

    /// The linear system about to be solved holds every module as its last
    /// evaluation stamped it. Called at the solve, not at the load: a load
    /// whose residual the globalization refuses is followed by another, and
    /// the convergence proof evaluates again at the solution.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn hold_solved_module_charges(&mut self) {
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices.hold_solved_charges();
        #[cfg(feature = "veriloga")]
        {
            for device in self.veriloga_devices.iter_charged_mut() {
                device.hold_solved_charges();
            }
            for host in &mut self.mixed_signal_hosts {
                host.hold_solved_charges();
            }
        }
    }

    /// Keep the charges the step's last solved balance held as the history of
    /// the next, in place of those the evaluation at the accepted solution
    /// just found; see
    /// [`rspice_veriloga::device::VerilogADevice::settle_solved_charges`].
    /// A mixed host settles inside its acceptance trial.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn settle_solved_module_charges(&mut self) {
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices.settle_solved_charges();
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_devices.iter_charged_mut() {
            device.settle_solved_charges();
        }
    }

    /// The Newton solve of a time step begins. Until [`Self::end_newton_solve`]
    /// a rate-limited output that steps over its window is linearized on the
    /// line inside it ([`rspice_veriloga_runtime::rate_limit`]).
    pub(crate) fn begin_newton_solve(&mut self) {
        self.xspice_output_iterates.rate_limited.clear();
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices.begin_newton_solve();
            for host in &mut self.mixed_signal_hosts {
                host.begin_newton_solve();
            }
        }
    }

    /// The linear system has been solved: what is evaluated from here on is
    /// the next Newton iterate, until the next solve.
    pub(crate) fn next_newton_iterate(&mut self) {
        self.xspice_output_iterates.rate_limited.next_iterate();
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices.next_newton_iterate();
            for host in &mut self.mixed_signal_hosts {
                host.next_newton_iterate();
            }
        }
    }

    /// The Newton solve of a time step is over, converged or not: every model
    /// is evaluated as it is.
    pub(crate) fn end_newton_solve(&mut self) {
        self.xspice_output_iterates.rate_limited.clear();
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices.end_newton_solve();
            for host in &mut self.mixed_signal_hosts {
                host.end_newton_solve();
            }
        }
    }

    /// Whether the last evaluation put a rate-limited output on its line. The
    /// stamped system is not the circuit's own there, so it proves nothing.
    pub(crate) fn stands_on_a_rate_limit_line(&self) -> bool {
        let stands = self.xspice_output_iterates.rate_limited.any_on_line();
        #[cfg(feature = "veriloga")]
        let stands = stands
            || self.veriloga_devices.stands_on_a_rate_limit_line()
            || self
                .mixed_signal_hosts
                .iter()
                .any(crate::xspice::verilog::MixedSignalHost::stands_on_a_rate_limit_line);
        stands
    }

    /// Prepare runtime-compiled Verilog-A devices for a transient timepoint.
    ///
    /// A zero interval is the t=0 static evaluation and carries no companion
    /// rule. Any other interval the rule cannot represent is refused rather
    /// than reduced to inactive coefficients: a module evaluated with its
    /// `ddt` contributions dropped is a different circuit, and the caller
    /// would see a converged, plausible, wrong solution instead of a failure.
    #[cfg(feature = "veriloga")]
    pub fn prepare_veriloga_timepoint(
        &mut self,
        time: Value,
        dt: Value,
        coefficients: &crate::numerics::integration::CompanionCoefficients,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        self.prepare_veriloga_timepoint_with_policy(
            time,
            dt,
            XspiceCompanionPolicy {
                coefficients,
                xyce_one_step_order2: false,
            },
            initial_step,
            final_step,
        )
    }

    /// Prepare both companion families from the circuit's equation policy.
    #[cfg(feature = "veriloga")]
    pub(crate) fn prepare_veriloga_timepoint_with_policy(
        &mut self,
        time: Value,
        dt: Value,
        companion: XspiceCompanionPolicy<'_>,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        let integration = companion.veriloga_rules(dt).map_err(|error| {
            format!("Verilog-A devices cannot advance to t={time:.16e}s: {error}")
        })?;
        // Validate the common step once, reporting any timestep failure in
        // device order after the analysis and time guards as before.
        let step = integration.for_timestep(dt);
        for device in self.veriloga_devices.iter_mut() {
            device.try_set_analysis_type(2).map_err(|error| {
                format!(
                    "Verilog-A device '{}' transient analysis setup failed: {error}",
                    device.name
                )
            })?;
            device
                .try_set_analysis_step(initial_step, final_step)
                .map_err(|error| {
                    format!(
                        "Verilog-A device '{}' transient analysis-step setup failed: {error}",
                        device.name
                    )
                })?;
            device.try_set_time(time).map_err(|error| {
                format!(
                    "Verilog-A device '{}' transient time setup failed: {error}",
                    device.name
                )
            })?;
            let step = step.as_ref().map_err(|error| {
                format!(
                    "Verilog-A device '{}' transient timestep setup failed: {error}",
                    device.name
                )
            })?;
            device.apply_integration_step(step);
        }
        for host in &mut self.mixed_signal_hosts {
            host.set_analysis_step(initial_step, final_step)
                .map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{}' analysis-step setup failed: {error}",
                        host.instance_name()
                    )
                })?;
        }
        Ok(())
    }

    /// Atomically commit runtime-compiled and build-time generated Verilog-A
    /// state after an accepted timestep.
    ///
    /// Returns whether any device newly raised `$discontinuity` at this
    /// step (a rising edge against the previous accepted step), so the
    /// stepper can place a fine restart without a level-true region
    /// pinning tiny steps forever.
    pub(crate) fn accept_all_veriloga_timestep(&mut self) -> Result<bool, String> {
        #[cfg(feature = "veriloga")]
        self.veriloga_devices.mark_pending_source_corner()?;
        self.validate_nonmixed_model_acceptance()?;
        let discontinuity = self.veriloga_discontinuity_rising();
        #[cfg(feature = "veriloga")]
        self.veriloga_devices.apply_validated_timestep_acceptance();
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .apply_validated_state_acceptance();
        Ok(discontinuity)
    }

    /// Whether a runtime Verilog-A instance holds an `absdelay`, so that the
    /// corners of the circuit's sources matter to it.
    pub(crate) fn veriloga_has_delays(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices.has_delays()
                || self
                    .mixed_signal_hosts
                    .iter()
                    .any(|host| host.analog_device().has_delays())
        }
        #[cfg(not(feature = "veriloga"))]
        {
            false
        }
    }

    /// Say whether the transient point about to be accepted lies on a corner
    /// of the circuit's sources, which an input an `absdelay` reads may
    /// share: the delay then lands a time point on its arrival. Return
    /// whether this point is itself such an arrival.
    pub(crate) fn set_veriloga_source_corner(
        &mut self,
        time: Value,
        at_corner: bool,
    ) -> Result<bool, crate::SimulationError> {
        #[cfg(feature = "veriloga")]
        {
            let mut arrival = false;
            for device in self.veriloga_waiting_devices() {
                arrival |= device.delay_arrives_at(time).map_err(|error| {
                    crate::SimulationError::Circuit(format!(
                        "Verilog-A delay arrival in '{}': {error}",
                        device.name
                    ))
                })?;
            }
            self.veriloga_devices.set_source_corner(at_corner, arrival);
            Ok(arrival)
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = (time, at_corner);
            Ok(false)
        }
    }

    /// An independent voltage source to ground fixes its node regardless of
    /// other delays. A node in the rest of the circuit may carry feedback.
    pub(crate) fn plan_veriloga_delay_inputs(&mut self, stop: f64, tolerance: f64) {
        #[cfg(not(feature = "veriloga"))]
        let _ = (stop, tolerance);
        #[cfg(feature = "veriloga")]
        {
            use crate::netlist::SourceSpec;
            use rspice_veriloga::device::DelayDriver;
            let mut driven = std::collections::HashMap::from([(0, DelayDriver::Constant(0.0))]);
            for (i, (&pos, &neg)) in self
                .voltage_sources
                .node_pos
                .iter()
                .zip(&self.voltage_sources.node_neg)
                .enumerate()
            {
                if pos == 0 || neg == 0 {
                    let drive = match &self.voltage_sources.source_specs[i] {
                        Some(SourceSpec::Pwl {
                            points,
                            delay: 0.0,
                            repeat_from: None,
                        }) if neg == 0 => DelayDriver::pwl(points, tolerance),
                        None | Some(SourceSpec::Dc(_) | SourceSpec::DcAc { .. }) => {
                            DelayDriver::Constant(if neg == 0 {
                                self.voltage_sources.dc_values[i]
                            } else {
                                -self.voltage_sources.dc_values[i]
                            })
                        }
                        _ => DelayDriver::Independent,
                    };
                    driven.insert(pos.max(neg), drive);
                }
            }
            let unknown = DelayDriver::Circuit;
            let pinned = |node| driven.get(&node).unwrap_or(&unknown);
            for device in self.veriloga_devices.iter_mut() {
                device.plan_delay_inputs(stop, pinned);
            }
            for host in &mut self.mixed_signal_hosts {
                host.plan_delay_inputs(stop, pinned);
            }
        }
    }

    /// One acceptance entry point for generated, runtime and mixed HDL models.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accept_model_transient_timestep(
        &mut self,
        time: Value,
        dt: Value,
        voltages: &[Value],
        coefficients: &crate::numerics::integration::CompanionCoefficients,
        initial_step: bool,
        final_step: bool,
    ) -> Result<bool, crate::SimulationError> {
        #[cfg(feature = "veriloga")]
        if self.has_mixed_signal_hosts() {
            return self.accept_mixed_and_analog_transient_timestep(
                time,
                dt,
                voltages,
                coefficients,
                initial_step,
                final_step,
            );
        }
        let _ = (time, dt, voltages, coefficients, initial_step, final_step);
        self.accept_all_veriloga_timestep()
            .map_err(crate::SimulationError::Circuit)
    }

    /// When each runtime-compiled Verilog-A device's step at the accepted
    /// point completes: an analog event there moved a value its analog block
    /// holds, and the new value is first solved this edge completion later,
    /// as a discrete value a mixed module reads at its left limit is
    /// (`MixedSignalHost::read_step_completion`).
    #[cfg(feature = "veriloga")]
    pub(crate) fn veriloga_event_step_completions(&self) -> impl Iterator<Item = Value> + '_ {
        self.veriloga_devices.iter_waiting().filter_map(|device| {
            device
                .accepted_event_step()
                .map(|time| time + crate::xspice::models::OFFICIAL_BRIDGE_TIMING_MIN)
        })
    }

    /// Candidate discontinuities must reach LTE control before acceptance.
    pub(crate) fn veriloga_discontinuity_rising(&self) -> bool {
        #[cfg(feature = "veriloga")]
        let discontinuity = self
            .veriloga_devices
            .iter_waiting()
            .any(rspice_veriloga::device::VerilogADevice::discontinuity_rising);
        #[cfg(not(feature = "veriloga"))]
        let discontinuity = false;
        #[cfg(feature = "veriloga-builtins-base")]
        let discontinuity = discontinuity || self.generated_veriloga_devices.discontinuity_rising();

        discontinuity
    }

    /// Tightest explicit or event bound across Verilog-A devices. An event
    /// may land on the solver floor and then move onto the stop time, so
    /// its bound must follow the actual landing through both adjustments.
    pub(crate) fn veriloga_timestep_bound(
        &self,
        landing: Option<Value>,
    ) -> Result<Option<Value>, String> {
        #[cfg(not(feature = "veriloga"))]
        let _ = landing;
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        return Ok(None);

        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        {
            let mut tightest: Option<Value> = None;
            #[cfg(feature = "veriloga")]
            for device in self.veriloga_waiting_devices() {
                let instance = &device.name;
                let Some(bound) = device
                    .try_transient_bound_step_at_landing(landing)
                    .map_err(|error| {
                        format!("Verilog-A device '{instance}' timestep bound failed: {error}")
                    })?
                else {
                    continue;
                };
                tightest = Some(tightest.map_or(bound, |current| current.min(bound)));
            }
            #[cfg(feature = "veriloga-builtins-base")]
            if let Some(bound) = self.generated_veriloga_devices.transient_step_bound()? {
                tightest = Some(tightest.map_or(bound, |current| current.min(bound)));
            }
            Ok(tightest)
        }
    }

    /// Whether the trapezoid has the rate of a runtime module's charge
    /// alternate at the last accepted step
    /// ([`rspice_veriloga::device::VerilogADevice::ringing_ddt_slots`]).
    pub(crate) fn module_charge_rings(&self) -> bool {
        #[cfg(not(feature = "veriloga"))]
        return false;

        #[cfg(feature = "veriloga")]
        self.veriloga_devices
            .iter_charged()
            .chain(self.mixed_signal_analog_devices())
            .any(|device| device.ringing_ddt_slots().next().is_some())
    }

    #[cfg(feature = "veriloga")]
    fn mixed_signal_analog_devices(
        &self,
    ) -> impl Iterator<Item = &rspice_veriloga::device::VerilogADevice> {
        self.mixed_signal_hosts
            .iter()
            .map(|host| host.analog_device())
    }

    /// Those of [`Self::veriloga_analog_devices`] whose module may have an
    /// event, a delay or a request for the time step.
    #[cfg(feature = "veriloga")]
    fn veriloga_waiting_devices(
        &self,
    ) -> impl Iterator<Item = &rspice_veriloga::device::VerilogADevice> {
        self.veriloga_devices
            .iter_waiting()
            .chain(self.mixed_signal_analog_devices())
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn veriloga_analog_devices(
        &self,
    ) -> impl Iterator<Item = &rspice_veriloga::device::VerilogADevice> {
        self.veriloga_devices
            .iter()
            .chain(self.mixed_signal_analog_devices())
    }

    /// The device `index` of [`Self::veriloga_analog_devices`].
    #[cfg(feature = "veriloga")]
    pub(crate) fn veriloga_analog_device_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut rspice_veriloga::device::VerilogADevice> {
        match index.checked_sub(self.veriloga_devices.len()) {
            None => self.veriloga_devices.iter_mut().nth(index),
            Some(host) => self
                .mixed_signal_hosts
                .get_mut(host)
                .map(|host| host.analog_device_mut()),
        }
    }

    /// Earliest interior root or transition corner requested by the final
    /// evaluation, and what a landing there holds of the crossing whose body
    /// runs at that time, if one does.
    pub(crate) fn veriloga_event_refinement_time(
        &self,
    ) -> Result<(Option<Value>, Option<super::AnalogEventLanding>), String> {
        #[cfg(not(feature = "veriloga"))]
        return Ok((None, None));

        #[cfg(feature = "veriloga")]
        {
            let mut refinement = super::mixed_signal::AnalogRefinement::default();
            for device in self.veriloga_devices.iter_waiting() {
                refinement.inspect(device).map_err(|error| {
                    format!(
                        "Verilog-A device '{}' event refinement failed: {error}",
                        device.name
                    )
                })?;
            }
            Ok((refinement.time, refinement.event()))
        }
    }

    /// Whether the accepted interval that began at `step_start` stopped short
    /// of the Verilog-A root it was cut for: no device fired a `cross` or
    /// `above` in it.
    ///
    /// Only runtime devices hold analog events. A build-time generated compact
    /// model has none, because the generated-Rust backend refuses them, so
    /// one in the circuit changes nothing here.
    pub(crate) fn veriloga_landing_left_root_unresolved(&self, step_start: Value) -> bool {
        #[cfg(feature = "veriloga")]
        {
            !self
                .veriloga_waiting_devices()
                .any(|device| device.cross_event_fired_since(step_start))
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = step_start;
            false
        }
    }

    /// Whether some Verilog-A instance can turn in the solve that lands on a
    /// crossing (`VerilogADevice::equations_step_in_place`).
    pub(crate) fn veriloga_equations_step_in_place(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_waiting_devices()
                .any(|device| device.equations_step_in_place())
        }
        #[cfg(not(feature = "veriloga"))]
        false
    }

    /// Whether the candidate just evaluated found a Verilog-A event at its own
    /// point and can hold the event's change
    /// (`VerilogADevice::found_event_in_place`).
    pub(crate) fn veriloga_candidate_holds_event_change(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_waiting_devices()
                .any(|device| device.found_event_in_place())
        }
        #[cfg(not(feature = "veriloga"))]
        false
    }

    /// Earliest instant strictly between `accepted` and `candidate` where some
    /// code model's next accepted evaluation would first act
    /// ([`crate::xspice::CodeModel::candidate_event_time`]).
    pub(crate) fn xspice_candidate_event_time(
        &self,
        accepted: Value,
        candidate: Value,
    ) -> Option<Value> {
        self.xspice_instances
            .iter()
            .filter_map(|instance| instance.candidate_event_time(candidate))
            .filter(|&time| time > accepted && time < candidate)
            .reduce(Value::min)
    }

    /// Earliest exact absolute event requested by accepted Verilog-A state.
    /// Runtime timer, sampled-filter, and slew corners participate so locked
    /// grids and checkpoint resume preserve the authoritative target rather
    /// than reconstructing it from a relative step bound.
    pub(crate) fn veriloga_transient_event_time(
        &self,
        accepted_time: Value,
    ) -> Result<Option<Value>, String> {
        if !accepted_time.is_finite() || accepted_time < 0.0 {
            return Err(format!(
                "Verilog-A event scheduling received invalid accepted time {accepted_time}"
            ));
        }

        #[cfg(feature = "veriloga")]
        let mut earliest: Option<Value> = None;
        #[cfg(not(feature = "veriloga"))]
        let earliest: Option<Value> = None;
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_waiting_devices() {
            let instance = &device.name;
            let Some(target) = device.try_transient_event_time().map_err(|error| {
                format!("Verilog-A device '{instance}' event scheduling failed: {error}")
            })?
            else {
                continue;
            };
            if !target.is_finite() || target <= accepted_time {
                return Err(format!(
                    "Verilog-A device '{instance}' event {target} is not strictly after accepted time {accepted_time}"
                ));
            }
            earliest = Some(earliest.map_or(target, |current| current.min(target)));
        }

        Ok(earliest)
    }

    /// What the point at `landing` holds of the runtime events
    /// [`Self::veriloga_transient_event_time`] answers with that are due by
    /// it. The most cautious of them decides.
    pub(crate) fn veriloga_event_landing(
        &self,
        landing: Value,
    ) -> Result<super::AnalogEventLanding, String> {
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_waiting_devices() {
            let held = device.try_transient_event_time().and_then(|target| {
                Ok(target.is_some_and(|target| target <= landing)
                    && device.landing_can_hold_event_change(landing)?)
            });
            if held.map_err(|error| {
                format!(
                    "Verilog-A device '{}' event landing failed: {error}",
                    device.name
                )
            })? {
                return Ok(super::AnalogEventLanding::MayHoldChange);
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = landing;
        Ok(super::AnalogEventLanding::LeftLimit)
    }

    /// The earliest activation any scheduler the engine lands points for has
    /// queued strictly after `accepted_time`, and the instance that owns it.
    ///
    /// Unlike [`Self::veriloga_transient_event_time`], which answers the
    /// stepper's question "is there an exact event target I must land on", this
    /// answers "is anything scheduled at all, and by whom". The two differ for
    /// a module whose discrete half runs free: its activations reach the solver
    /// as runtime breakpoints collected from the digital queue rather than as
    /// an analog event target, so the event-target query is empty while the
    /// queue is not. Both are folded here, and the mixed instance is named by
    /// the deck name its discrete half is registered under.
    ///
    /// The three schedulers whose activations `accepted_veriloga_event_time`
    /// lands are all folded, because a run pinned at the solver's floor is the
    /// same fact about the same stepper whichever of them is asking: a
    /// Verilog-A/AMS instance, a code model sharing an event net with one, and
    /// a generated built-in device's timer. Each is named as the kind of thing
    /// it is — [`ScheduleOwner`] carries the noun — so a refusal never calls a
    /// code model a Verilog-A module.
    ///
    /// The owner is itself optional: enrolled mixed instances schedule into
    /// one shared process queue, and while that queue can say which process an
    /// activation belongs to — and therefore which module — it also holds
    /// wakeups that belong to no module at all. An uncoupled code-model event
    /// net is deliberately not folded either: its events reach the stepper
    /// only through the breakpoint manager, which is free to coalesce them, so
    /// no point is landed *because of* one and there is nothing here to
    /// attribute.
    ///
    /// Called once per accepted transient point, so it allocates nothing and
    /// borrows the instance name rather than rendering it.
    pub(crate) fn veriloga_scheduled_activation(
        &self,
        accepted_time: Value,
    ) -> Option<(Option<ScheduleOwner<'_>>, Value)> {
        let mut owner: Option<(Option<ScheduleOwner<'_>>, Value)> = None;
        #[cfg(feature = "veriloga")]
        {
            let analog = self.veriloga_devices.iter_waiting().flat_map(|device| {
                device
                    .try_transient_event_time()
                    .ok()
                    .flatten()
                    .map(|target| (Some(veriloga_schedule_owner(&device.name)), target))
            });
            let mixed = self.mixed_signal_hosts.iter().flat_map(|host| {
                let instance = host.instance_name();
                let analog_target = host
                    .analog_device()
                    .try_transient_event_time()
                    .ok()
                    .flatten();
                // A standalone host runs its own queue. An enrolled one is a
                // value view, and answers `None` here; its activations are the
                // coordinator's, folded in below.
                let digital_target = host.next_event_time().ok().flatten();
                [analog_target, digital_target]
                    .into_iter()
                    .flatten()
                    .map(move |target| (Some(veriloga_schedule_owner(instance)), target))
            });
            for candidate in analog.chain(mixed) {
                fold_scheduled_activation(&mut owner, Some(candidate), accepted_time);
            }
        }
        // The shared process queue every enrolled instance schedules into, and
        // the code-model queue coupled to it: the two discrete lanes, folded by
        // their own owner. The wheel is one queue for every instance, but the
        // kernel still knows which process drew the earliest event and the
        // linker knows which instance owns that process, so a deck with several
        // mixed modules is attributed as precisely as a deck with one; a
        // coupled code model's events are landed on the same contract a mixed
        // activation is, so a point landed at the floor for one is paced by a
        // schedule exactly as a mixed tick is. Asked in every build: a circuit
        // without the Verilog-A/AMS route has no wheel and no coupling, and the
        // scheduler answers `None` for both lanes there.
        fold_scheduled_activation(
            &mut owner,
            self.scheduler
                .next_activation(scheduler::ActivationLanes::scheduled(accepted_time))
                .ok()
                .flatten()
                .map(|activation| (activation.owner, activation.seconds())),
            accepted_time,
        );
        // The single-host fallback, for the wakeups the shared wheel holds
        // that belong to no process of the design: its own nonblocking-update
        // wakeup, external bit drivers. Every other lane names an owner, so
        // this can only reach an unattributed wheel activation, and only on a
        // deck where there is exactly one module it could belong to.
        #[cfg(feature = "veriloga")]
        if let Some((instance @ None, _)) = owner.as_mut()
            && let [only] = self.mixed_signal_hosts.as_slice()
        {
            *instance = Some(veriloga_schedule_owner(only.instance_name()));
        }
        owner
    }

    /// Every mixed Verilog-AMS instance in the circuit, in circuit order.
    ///
    /// What a diagnostic falls back to when
    /// [`Self::veriloga_scheduled_activation`] reports a schedule it cannot
    /// attribute: the set of modules one of which must own it is a better
    /// subject than "something". It allocates, and is called only on the way
    /// to a report or a refusal.
    pub(crate) fn mixed_digital_instance_names(&self) -> Vec<&str> {
        #[cfg(feature = "veriloga")]
        let names: Vec<&str> = self
            .mixed_signal_hosts
            .iter()
            .map(|host| host.instance_name())
            .collect();
        #[cfg(not(feature = "veriloga"))]
        let names: Vec<&str> = Vec::new();
        names
    }

    /// Whether every XSPICE code model's outputs stopped moving between the
    /// last two Newton iterates at this candidate point.
    ///
    /// One rule, for every analysis: compare the outputs of two *consecutive
    /// iterates*. That is ngspice's code-model criterion (`MIFconvTest`), and
    /// it is the only reading under which the term says anything — a code
    /// model's outputs reach the matrix as stamps, so the solution norm
    /// already measures whatever moves with the solution, and what this adds
    /// is the part that does not: an output that keeps moving from one
    /// evaluation to the next at a fixed candidate is not a converged model,
    /// however well the nodal equations balance.
    ///
    /// The iterates come from [`XspiceOutputIterates`] rather than from the
    /// instances because the transient probe that produced them is rolled
    /// back; see that type for what reading the instances would compare
    /// instead.
    ///
    /// A circuit whose code models are enrolled in a mixed Verilog-AMS
    /// boundary evaluates them through the joint candidate, which records no
    /// iterate here; their settling is that boundary's criterion, and this one
    /// abstains rather than answering from an image it never saw.
    pub fn xspice_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        self.xspice_output_iterates.converged(criteria)
    }

    /// XSPICE instance-level reasons that prevent transient checkpoint resume.
    pub(crate) fn xspice_checkpoint_resume_blockers(&self) -> Vec<String> {
        self.xspice_instances
            .iter()
            .filter_map(|instance| instance.checkpoint_resume_blocker())
            .collect()
    }

    /// Serializable XSPICE instance state for transient checkpoint files.
    pub(crate) fn xspice_checkpoint_instance_states(&self) -> Vec<XspiceInstanceCheckpoint> {
        self.xspice_instances
            .iter()
            .map(|instance| instance.checkpoint_state())
            .collect()
    }

    /// Restore XSPICE instance state from a transient checkpoint.
    pub(crate) fn restore_xspice_checkpoint_instance_states(
        &mut self,
        checkpoints: &[XspiceInstanceCheckpoint],
    ) -> Result<(), String> {
        self.validate_xspice_checkpoint_instance_states(checkpoints)?;
        for (instance, checkpoint) in self.xspice_instances.iter_mut().zip(checkpoints) {
            instance.make_mut().restore_checkpoint_state(checkpoint)?;
        }
        Ok(())
    }

    pub(crate) fn validate_xspice_checkpoint_instance_states(
        &self,
        checkpoints: &[XspiceInstanceCheckpoint],
    ) -> Result<(), String> {
        if self.xspice_instances.len() != checkpoints.len() {
            return Err(format!(
                "checkpoint code-model shape mismatch: {} instance state(s) captured, \
                 circuit has {} instance(s)",
                checkpoints.len(),
                self.xspice_instances.len()
            ));
        }

        for (instance, checkpoint) in self.xspice_instances.iter().zip(checkpoints) {
            instance.validate_checkpoint_state(checkpoint)?;
        }
        Ok(())
    }

    /// Zero-based node-voltage entries excluded from generic transient LTE
    /// because an external model owns explicit step-history semantics there.
    ///
    /// A model says so per output port, and a D/A converter's `out` is the one
    /// this matters most for: at an edge its source moves discontinuously, the
    /// predictor still carries the slope from before it, and the difference
    /// reads as truncation error at every candidate width, a retry ladder down
    /// to the solver floor.
    pub(crate) fn transient_voltage_lte_excluded_nodes(&self) -> Vec<usize> {
        let mut nodes = Vec::new();
        for instance in &self.xspice_instances {
            nodes.extend(instance.transient_voltage_lte_excluded_nodes());
        }
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::StaticMatrix;
    use crate::xspice::{
        AnalysisType, CmContext, CmError, CmResult, CodeModel, DigitalValue, EvaluationPhase,
        EventValue, ParamSpec, PortConnection, PortDirection, PortSpec, PortType, XspiceInstance,
    };
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex};

    /// One fold rule for every scheduler, and a noun that travels with each
    /// name.
    ///
    /// The rule is what makes a single count and a single message legitimate
    /// across three queues: an activation is a candidate only if it is finite
    /// and strictly after the accepted point, the earliest wins, and a tie
    /// leaves the one already held. The noun is what keeps the resulting
    /// refusal honest — a code model named as a Verilog-A module sends its
    /// reader to the wrong half of a coupled deck.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    #[test]
    fn a_scheduled_activation_folds_on_one_rule_and_names_the_kind_of_owner() {
        const ACCEPTED: Value = 1.0e-9;
        let mixed = ScheduleOwner {
            kind: "Verilog-A/AMS instance",
            name: "x1",
        };
        let code_model = ScheduleOwner {
            kind: "code-model instance",
            name: "aring",
        };
        let generated = ScheduleOwner {
            kind: "generated Verilog-A device",
            name: "n1",
        };

        assert_eq!(mixed.subject(), "Verilog-A/AMS instance 'x1'");
        assert_eq!(code_model.subject(), "code-model instance 'aring'");
        assert_eq!(generated.subject(), "generated Verilog-A device 'n1'");

        let mut owner = None;
        fold_scheduled_activation(&mut owner, None, ACCEPTED);
        assert_eq!(owner, None, "nothing queued is not an activation");

        for refused in [ACCEPTED, ACCEPTED - 1.0e-12, Value::NAN, Value::INFINITY] {
            fold_scheduled_activation(&mut owner, Some((Some(mixed), refused)), ACCEPTED);
            assert_eq!(
                owner, None,
                "{refused:e} is not an activation strictly after {ACCEPTED:e}"
            );
        }

        fold_scheduled_activation(
            &mut owner,
            Some((Some(mixed), ACCEPTED + 1.0e-12)),
            ACCEPTED,
        );
        fold_scheduled_activation(
            &mut owner,
            Some((Some(code_model), ACCEPTED + 1.0e-15)),
            ACCEPTED,
        );
        assert_eq!(
            owner,
            Some((Some(code_model), ACCEPTED + 1.0e-15)),
            "the earliest activation owns the point, whichever queue holds it"
        );

        fold_scheduled_activation(
            &mut owner,
            Some((Some(generated), ACCEPTED + 1.0e-15)),
            ACCEPTED,
        );
        assert_eq!(
            owner,
            Some((Some(code_model), ACCEPTED + 1.0e-15)),
            "a tie leaves the owner already holding the time"
        );

        fold_scheduled_activation(&mut owner, Some((None, ACCEPTED + 1.0e-16)), ACCEPTED);
        assert_eq!(
            owner,
            Some((None, ACCEPTED + 1.0e-16)),
            "an unattributable wakeup still wins on time; the diagnostic falls back"
        );
    }

    /// A code-model queue with no mixed module beside it is deliberately
    /// outside the classification.
    ///
    /// Coupling is what makes an XSPICE event a *landed* activation: the
    /// stepper folds the queue into `accepted_veriloga_event_time` only for a
    /// deck with shared event nets, and only a landed activation sets the
    /// width of an accepted point. An uncoupled queue reaches the stepper
    /// through the breakpoint manager, which is free to coalesce it, so there
    /// is no point the schedule can be said to have paced and nothing here to
    /// attribute.
    #[cfg(feature = "veriloga")]
    #[test]
    fn an_uncoupled_code_model_queue_is_not_a_scheduled_activation() {
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("out");
        circuit.scheduler.xspice_event_queue.make_mut().schedule(
            1.0e-12,
            node,
            "out",
            "aring",
            0,
            EventValue::Digital(DigitalValue::one()),
        );

        assert!(!circuit.has_coupled_event_nets());
        assert_eq!(
            circuit.veriloga_scheduled_activation(0.0),
            None,
            "an uncoupled code-model event paces no accepted point"
        );
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn simparam_gmin_updates_survive_nonlinear_device_rollback() {
        use crate::device::veriloga::{Compiler, VerilogADevice};
        let runtime=Compiler::default().compile_runtime("module query(p); inout p; electrical p; analog I(p)<+$simparam(\"gmin\",7.0)*V(p); endmodule",None).unwrap();
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("p");
        let device = VerilogADevice::try_new_with_canonical_ir(
            "QUERY",
            runtime.model,
            &runtime.canonical_ir,
            &[node],
        )
        .unwrap();
        circuit.add_veriloga_device(device);
        let mut snapshot = Some(circuit.nonlinear_state_snapshot());
        for gmin in [0.0, 1e-9, 2e-6] {
            circuit.set_semiconductor_junction_gmin(gmin);
            if let Some(previous) = snapshot.take() {
                circuit.restore_nonlinear_state(previous);
            }
            let device = circuit.veriloga_devices.get_mut(0).unwrap();
            device.update_voltages(&[3.0]);
            assert_eq!(device.try_evaluate().unwrap(), [3.0 * gmin]);
            assert_eq!(
                device
                    .try_compute_jacobian()
                    .unwrap()
                    .first()
                    .map_or(0.0, |entry| entry.value),
                gmin
            );
        }
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn failed_analysis_phase_guard_preserves_every_runtime_instance() {
        use crate::device::veriloga::{Compiler, VerilogADevice};
        use rspice_veriloga_runtime::AnalogAnalysisPhase;
        let source = r#"module atomic_phase(p,n);
inout p,n; electrical p,n;
parameter integer fail=0;
analog if (sqrt(1-2*fail*analysis("nodeset")))
  I(p,n)<+(1+analysis("nodeset"))*V(p,n);
endmodule"#;
        let compiler = Compiler::default();
        let model = compiler.compile(source).unwrap();
        let canonical = compiler.compile_canonical_ir(source).unwrap();
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("p");
        for name in ["first", "second"] {
            let mut device = VerilogADevice::try_new_with_canonical_ir(
                name,
                model.clone(),
                &canonical,
                &[node, 0],
            )
            .unwrap();
            if name == "second" {
                device.try_set_parameter("fail", 1.0).unwrap();
            }
            circuit.add_veriloga_device(device);
        }
        circuit.begin_veriloga_equilibrium_analysis(0).unwrap();
        let error = circuit
            .set_veriloga_analysis_phase(AnalogAnalysisPhase::Nodeset)
            .unwrap_err();
        assert!(error.contains("second"), "{error}");
        for device in circuit.veriloga_devices.iter_mut() {
            device.try_stamp(&[3.0], |_, _, _| {}, |_, _| {}).unwrap();
            assert_eq!(device.try_evaluate().unwrap()[0], 3.0, "{}", device.name);
        }
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn failed_analysis_initialization_preserves_every_runtime_instance() {
        use crate::device::veriloga::{Compiler, VerilogADevice};
        let source = r#"module atomic_initial(p,n);
inout p,n; electrical p,n;
parameter integer fail=0;
real scale;
analog initial if (fail && analysis("tran")) scale=sqrt(-1); else scale=2;
analog I(p,n)<+scale*V(p,n)+ddt(V(p,n));
endmodule"#;
        let compiler = Compiler::default();
        let model = compiler.compile(source).unwrap();
        let canonical = compiler.compile_canonical_ir(source).unwrap();
        let mut circuit = CircuitData::new();
        let node = circuit.get_or_create_node("p");
        for name in ["first", "second"] {
            let mut device = VerilogADevice::try_new_with_canonical_ir(
                name,
                model.clone(),
                &canonical,
                &[node, 0],
            )
            .unwrap();
            if name == "second" {
                device.try_set_parameter("fail", 1.0).unwrap();
            }
            circuit.add_veriloga_device(device);
        }
        circuit.begin_veriloga_analysis(0).unwrap();
        for device in circuit.veriloga_devices.iter_mut() {
            device.try_stamp(&[3.0], |_, _, _| {}, |_, _| {}).unwrap();
            device.try_advance_state().unwrap();
        }
        let previous = circuit.veriloga_devices.checkpoint_states().unwrap();
        let error = circuit.begin_veriloga_analysis(2).unwrap_err();
        assert!(error.contains("second"), "{error}");
        assert_eq!(
            circuit.veriloga_devices.checkpoint_states().unwrap(),
            previous
        );
        circuit
            .veriloga_devices
            .get_mut(1)
            .unwrap()
            .try_set_parameter("fail", 0.0)
            .unwrap();
        circuit.begin_veriloga_analysis(2).unwrap();
        for device in circuit.veriloga_devices.iter_mut() {
            assert_eq!(device.try_evaluate().unwrap()[0], 6.0);
        }
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn failed_continuation_static_guard_preserves_all_runtime_instances() {
        use crate::device::veriloga::{Compiler, VerilogADevice};
        let source = r#"module continued_guard(p,n);
inout p,n; electrical p,n;
real scale;
analog initial scale=2;
analog if (sqrt(302.0-$temperature)) I(p,n)<+scale*V(p,n);
endmodule"#;
        let compiler = Compiler::default();
        let model = compiler.compile(source).unwrap();
        let canonical = compiler.compile_canonical_ir(source).unwrap();
        let build = |temperatures: [f64; 2]| {
            let mut circuit = CircuitData::new();
            let node = circuit.get_or_create_node("p");
            for (name, temperature) in ["first", "second"].into_iter().zip(temperatures) {
                let mut device = VerilogADevice::try_new_with_canonical_ir(
                    name,
                    model.clone(),
                    &canonical,
                    &[node, 0],
                )
                .unwrap();
                device.try_set_temperature(temperature).unwrap();
                circuit.add_veriloga_device(device);
            }
            circuit
        };
        let mut original = build([300.0; 2]);
        original.begin_veriloga_equilibrium_analysis(0).unwrap();
        let accepted = original.capture_veriloga_dc_accepted_state().unwrap();
        let mut rebuilt = build([301.0, 303.0]);
        rebuilt.prepare_veriloga_analysis_continuation(0).unwrap();
        let values = |circuit: &CircuitData| {
            circuit
                .veriloga_devices
                .iter()
                .map(|device| {
                    device
                        .variables()
                        .map(|(_, value)| value)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let before = values(&rebuilt);
        let error = rebuilt
            .restore_veriloga_dc_accepted_state(&accepted)
            .unwrap_err();
        assert!(error.contains("static condition"), "{error}");
        assert_eq!(
            values(&rebuilt),
            before,
            "a failing later instance must not install the earlier one"
        );
    }

    #[cfg(feature = "veriloga-model-vbic13")]
    fn generated_dc_carrier_circuit(
        instance_name: &str,
        terminal_names: &[&str],
        add_unrelated_node_first: bool,
        temperature: Value,
    ) -> CircuitData {
        let descriptor =
            crate::device::veriloga_builtins::generated_veriloga_model_descriptor("vbic13")
                .expect("VBIC 1.3 generated descriptor");
        assert_eq!(terminal_names.len(), descriptor.terminals.len());
        let mut circuit = CircuitData::new();
        if add_unrelated_node_first {
            circuit.get_or_create_node("unrelated");
        }
        let mut nodes = terminal_names
            .iter()
            .map(|name| circuit.get_or_create_node(name))
            .collect::<Vec<_>>();
        nodes.resize(descriptor.total_node_count, 0);
        let instance = crate::device::veriloga_builtins::BuiltinVerilogAInstance::standalone(
            "vbic13",
            instance_name,
            nodes,
            vec![0; descriptor.branch_count],
            temperature,
            &[],
        )
        .expect("generated VBIC carrier instance");
        circuit.add_generated_veriloga_device(instance);
        circuit
    }

    #[cfg(feature = "veriloga-model-vbic13")]
    #[test]
    fn generated_dc_carrier_uses_semantic_topology_not_raw_node_ids() {
        let source = generated_dc_carrier_circuit("QSTATE", &["c", "b", "e"], false, 300.15);
        let mut carrier = source
            .capture_veriloga_dc_accepted_state()
            .expect("capture generated accepted state");
        carrier.generated[0].checkpoint.state.event_variables[0] = 7.0;

        let mut renumbered = generated_dc_carrier_circuit("qstate", &["c", "b", "e"], true, 350.15);
        renumbered
            .restore_veriloga_dc_accepted_state(&carrier)
            .expect("case-folded instance and semantically identical terminals restore");
        let restored = renumbered
            .capture_veriloga_dc_accepted_state()
            .expect("recapture restored generated state");
        assert_eq!(
            restored.generated[0].checkpoint.state.event_variables[0],
            7.0
        );

        let mut rewired =
            generated_dc_carrier_circuit("QSTATE", &["other", "b", "e"], false, 300.15);
        let error = rewired
            .restore_veriloga_dc_accepted_state(&carrier)
            .expect_err("changed external topology must fail closed");
        assert!(error.contains("no matching accepted instance"), "{error}");
    }

    #[test]
    fn apply_xspice_events_resolves_real_cancellation_in_stable_driver_order() {
        // All three identity components participate in the order. Publication
        // and insertion order must not select which finite term disappears.
        for identities in [
            [("a", "out", 0), ("b", "out", 0), ("c", "out", 0)],
            [("a", "a", 0), ("a", "b", 0), ("a", "c", 0)],
            [("a", "out", 0), ("a", "out", 1), ("a", "out", 2)],
        ] {
            for order in [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ] {
                let mut values = SharedXspiceEventValues::default();
                let mut queue = SharedXspiceEventQueue::new();
                for index in order {
                    let (instance, port, element) = identities[index];
                    queue.make_mut().schedule(
                        1e-9,
                        1,
                        port,
                        instance,
                        element,
                        EventValue::Real([1e16, -1e16, 1.0][index]),
                    );
                }
                let mut digital = Vec::new();
                let mut real = Vec::new();
                apply_xspice_events_at_or_before(
                    &mut values,
                    &mut queue,
                    &mut digital,
                    &mut real,
                    1e-9,
                )
                .unwrap();
                assert_eq!(values.real_values[&1].to_bits(), 1.0f64.to_bits());
                // A later update must use that same ordering, not the order in
                // which the previously accepted driver bank was populated.
                let (instance, port, element) = identities[2];
                queue
                    .make_mut()
                    .schedule(2e-9, 1, port, instance, element, EventValue::Real(2.0));
                apply_xspice_events_at_or_before(
                    &mut values,
                    &mut queue,
                    &mut digital,
                    &mut real,
                    2e-9,
                )
                .unwrap();
                assert_eq!(values.real_values[&1].to_bits(), 2.0f64.to_bits());
            }
        }
    }

    #[test]
    fn apply_xspice_events_resolves_touched_nodes_from_node_driver_maps() {
        let mut event_values = SharedXspiceEventValues::default();
        let mut queue = SharedXspiceEventQueue::new();
        let event_queue = queue.make_mut();
        let mut touched_digital_nodes = Vec::with_capacity(4);
        let mut touched_real_nodes = Vec::with_capacity(4);
        let digital_capacity = touched_digital_nodes.capacity();
        let real_capacity = touched_real_nodes.capacity();

        event_queue.schedule(
            1.0e-9,
            1,
            "out_a",
            "d_a",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        event_queue.schedule(
            1.0e-9,
            1,
            "out_b",
            "d_b",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        event_queue.schedule(1.0e-9, 2, "out_a", "r_a", 0, EventValue::Real(1.0));
        event_queue.schedule(1.0e-9, 2, "out_b", "r_b", 0, EventValue::Real(2.0));

        assert!(
            apply_xspice_events_at_or_before(
                &mut event_values,
                &mut queue,
                &mut touched_digital_nodes,
                &mut touched_real_nodes,
                1.0e-9,
            )
            .expect("a queue nothing feeds back into settles")
        );

        assert_eq!(touched_digital_nodes, vec![1]);
        assert_eq!(touched_real_nodes, vec![2]);
        assert_eq!(touched_digital_nodes.capacity(), digital_capacity);
        assert_eq!(touched_real_nodes.capacity(), real_capacity);
        assert_eq!(
            event_values
                .digital_drivers
                .get(&1)
                .map(|drivers| drivers.len()),
            Some(2)
        );
        assert_eq!(
            event_values
                .real_drivers
                .get(&2)
                .map(|drivers| drivers.len()),
            Some(2)
        );
        assert_eq!(
            event_values.digital_values.get(&1).copied(),
            Some(DigitalValue::one())
        );
        assert_eq!(
            event_values.digital_event_times.get(&1).copied(),
            Some(1.0e-9)
        );
        assert_eq!(event_values.real_values.get(&2).copied(), Some(3.0));
        assert_eq!(event_values.real_event_times.get(&2).copied(), Some(1.0e-9));
        assert!(queue.is_empty());

        assert!(
            !apply_xspice_events_at_or_before(
                &mut event_values,
                &mut queue,
                &mut touched_digital_nodes,
                &mut touched_real_nodes,
                1.0e-9,
            )
            .expect("an empty queue settles")
        );

        assert!(touched_digital_nodes.is_empty());
        assert!(touched_real_nodes.is_empty());
        assert_eq!(touched_digital_nodes.capacity(), digital_capacity);
        assert_eq!(touched_real_nodes.capacity(), real_capacity);
    }

    #[test]
    fn event_trace_drain_preserves_physical_slots_and_atomic_driver_resolution() {
        use crate::xspice::event_trace::EventTracePoint;
        let mut values = SharedXspiceEventValues::default();
        values
            .make_mut()
            .traces
            .configure(std::sync::Arc::from([true, true, false]));
        let mut queue = SharedXspiceEventQueue::new();
        for (time, bit, real) in [
            (1e-9, DigitalValue::one(), 3.0),
            (2e-9, DigitalValue::zero(), 5.0),
            (3e-9, DigitalValue::one(), 7.0),
        ] {
            for driver in ["a", "b"] {
                queue
                    .make_mut()
                    .schedule(time, 1, "q", driver, 0, EventValue::Digital(bit));
                queue
                    .make_mut()
                    .schedule(time, 2, "r", driver, 0, EventValue::Real(real));
            }
            queue
                .make_mut()
                .schedule(time, 3, "hidden", "c", 0, EventValue::Digital(bit));
        }
        let before = values.clone();
        apply_xspice_events_at_or_before(
            &mut values,
            &mut queue,
            &mut Vec::new(),
            &mut Vec::new(),
            4e-9,
        )
        .unwrap();
        let mut changes = crate::xspice::event_trace::EventChanges::default();
        values.make_mut().traces.drain_into(&mut changes);
        changes.nets.sort_unstable();
        changes.nets.dedup();
        assert_eq!(changes.nets, [1, 2, 3], "an untraced net is named too");
        assert_eq!(
            changes.points,
            vec![
                EventTracePoint {
                    time: 1e-9,
                    node: 1,
                    value: EventValue::Digital(DigitalValue::one())
                },
                EventTracePoint {
                    time: 1e-9,
                    node: 2,
                    value: EventValue::Real(6.0)
                },
                EventTracePoint {
                    time: 2e-9,
                    node: 1,
                    value: EventValue::Digital(DigitalValue::zero())
                },
                EventTracePoint {
                    time: 2e-9,
                    node: 2,
                    value: EventValue::Real(10.0)
                },
                EventTracePoint {
                    time: 3e-9,
                    node: 1,
                    value: EventValue::Digital(DigitalValue::one())
                },
                EventTracePoint {
                    time: 3e-9,
                    node: 2,
                    value: EventValue::Real(14.0)
                },
            ]
        );
        assert!(
            before.traces.is_empty(),
            "trial capture must not mutate the accepted image"
        );
    }

    /// A net one point holds back is looked at again at the next, whether or
    /// not it moves there, and at no point after that.
    #[test]
    fn a_held_event_net_is_among_the_changes_of_the_next_point_alone() {
        use crate::xspice::{DigitalValue, EventValue};

        let mut circuit = CircuitData::new();
        circuit.configure_event_traces(&[true, true, true]);
        circuit.hold_event_net(3);
        circuit
            .scheduler
            .xspice_event_values
            .make_mut()
            .traces
            .record(1e-9, 1, EventValue::Digital(DigitalValue::one()));
        let mut points = Vec::new();
        circuit.drain_event_changes(&mut points);
        assert_eq!(circuit.changed_event_nets(), [1, 3]);
        assert_eq!(points.len(), 1, "holding a net changes no value");
        circuit.drain_event_changes(&mut points);
        assert!(circuit.changed_event_nets().is_empty());
        assert!(points.is_empty());
    }

    #[test]
    fn apply_xspice_events_preserves_vector_driver_elements_on_same_node() {
        let mut event_values = SharedXspiceEventValues::default();
        let mut queue = SharedXspiceEventQueue::new();
        let event_queue = queue.make_mut();
        let mut touched_digital_nodes = Vec::new();
        let mut touched_real_nodes = Vec::new();

        event_queue.schedule(
            1.0e-9,
            1,
            "out",
            "vector_driver",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        event_queue.schedule(
            1.0e-9,
            1,
            "out",
            "vector_driver",
            1,
            EventValue::Digital(DigitalValue::one()),
        );
        event_queue.schedule(
            1.0e-9,
            2,
            "real_out",
            "real_vector_driver",
            0,
            EventValue::Real(1.0),
        );
        event_queue.schedule(
            1.0e-9,
            2,
            "real_out",
            "real_vector_driver",
            1,
            EventValue::Real(2.0),
        );

        assert!(
            apply_xspice_events_at_or_before(
                &mut event_values,
                &mut queue,
                &mut touched_digital_nodes,
                &mut touched_real_nodes,
                1.0e-9,
            )
            .expect("a queue nothing feeds back into settles")
        );

        assert_eq!(
            event_values
                .digital_drivers
                .get(&1)
                .map(|drivers| drivers.len()),
            Some(2)
        );
        assert_eq!(
            event_values
                .real_drivers
                .get(&2)
                .map(|drivers| drivers.len()),
            Some(2)
        );
        assert_eq!(
            event_values.digital_values.get(&1).copied(),
            Some(DigitalValue::one())
        );
        assert_eq!(event_values.real_values.get(&2).copied(), Some(3.0));
    }

    struct OutputModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    impl OutputModel {
        fn new(port_type: PortType) -> Self {
            Self {
                ports: vec![PortSpec {
                    name: "out".to_string(),
                    direction: PortDirection::Out,
                    default_type: port_type,
                    allowed_types: vec![port_type],
                    is_vector: false,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: String::new(),
                }],
                params: Vec::new(),
            }
        }
    }

    impl CodeModel for OutputModel {
        fn name(&self) -> &str {
            "output_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            ctx.set_output("out", 1.0);
            Ok(())
        }
    }

    /// A code model whose output is not finite at the point it was asked
    /// about.
    ///
    /// The `cm_` ABI has no channel for a model to refuse a point, so this is
    /// what a division by a control input the iterate drove to zero, or an
    /// exponential of a control input the iterate drove too far, actually
    /// looks like from the engine's side.
    struct NonFiniteOutputModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    impl NonFiniteOutputModel {
        fn new(port_type: PortType) -> Self {
            Self {
                ports: OutputModel::new(port_type).ports,
                params: Vec::new(),
            }
        }
    }

    impl CodeModel for NonFiniteOutputModel {
        fn name(&self) -> &str {
            "non_finite_output_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            ctx.set_output("out", f64::NAN);
            Ok(())
        }
    }

    struct ControlledVoltageModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    struct VectorControlledVoltageModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    struct VectorOutputControlledVoltageModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    impl ControlledVoltageModel {
        fn new() -> Self {
            Self {
                ports: vec![
                    PortSpec::input("in", PortType::Voltage),
                    PortSpec::output("out", PortType::Voltage),
                ],
                params: Vec::new(),
            }
        }
    }

    impl VectorControlledVoltageModel {
        fn new() -> Self {
            Self {
                ports: vec![
                    PortSpec::vector_input("in", PortType::Voltage),
                    PortSpec::output("out", PortType::Voltage),
                ],
                params: Vec::new(),
            }
        }
    }

    impl VectorOutputControlledVoltageModel {
        fn new() -> Self {
            Self {
                ports: vec![
                    PortSpec::vector_input("in", PortType::Voltage),
                    PortSpec::vector_output("out", PortType::Voltage),
                ],
                params: Vec::new(),
            }
        }
    }

    impl CodeModel for ControlledVoltageModel {
        fn name(&self) -> &str {
            "controlled_voltage_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let input = ctx.input("in");
            ctx.set_output_with_partial("out", 2.0 * input + 1.0, 2.0);
            Ok(())
        }

        fn output_input_partials(
            &self,
            ctx: &CmContext,
            output_port: &str,
        ) -> Vec<(String, Value)> {
            if output_port.eq_ignore_ascii_case("out") {
                vec![("in".to_string(), ctx.partial("out"))]
            } else {
                Vec::new()
            }
        }
    }

    impl CodeModel for VectorControlledVoltageModel {
        fn name(&self) -> &str {
            "vector_controlled_voltage_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let input = ctx.input_vector("in").get(1).copied().unwrap_or(0.0);
            ctx.set_output_with_partial("out", 3.0 * input + 1.0, 0.0);
            Ok(())
        }

        fn output_input_vector_partials(
            &self,
            _ctx: &CmContext,
            output_port: &str,
        ) -> Vec<(String, usize, Value)> {
            if output_port.eq_ignore_ascii_case("out") {
                vec![("in".to_string(), 1, 3.0)]
            } else {
                Vec::new()
            }
        }
    }

    impl CodeModel for VectorOutputControlledVoltageModel {
        fn name(&self) -> &str {
            "vector_output_controlled_voltage_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let inputs = ctx.input_vector("in");
            let in0 = inputs.first().copied().unwrap_or(0.0);
            let in1 = inputs.get(1).copied().unwrap_or(0.0);
            ctx.set_output_vector("out", vec![2.0 * in0 + 1.0, 3.0 * in1 + 1.0])?;
            Ok(())
        }

        fn output_vector_input_vector_partials(
            &self,
            _ctx: &CmContext,
            output_port: &str,
            output_index: usize,
        ) -> Vec<(String, usize, Value)> {
            if !output_port.eq_ignore_ascii_case("out") {
                return Vec::new();
            }
            match output_index {
                0 => vec![("in".to_string(), 0, 2.0)],
                1 => vec![("in".to_string(), 1, 3.0)],
                _ => Vec::new(),
            }
        }
    }

    struct FailingModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    struct BreakpointModel {
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    struct FeedbackInverterModel;

    struct EventOutputProbeModel {
        calls: Arc<Mutex<usize>>,
    }

    struct PhaseProbeModel {
        seen_phases: Arc<Mutex<Vec<EvaluationPhase>>>,
    }

    /// Drives one analog output from a caller-supplied script, one entry per
    /// evaluation, and repeats the last entry once the script runs out.
    ///
    /// The script lives in the model rather than in the instance context, and
    /// the trial rollback restores the instance, not the model — so successive
    /// probes really do see successive values, which is the situation the
    /// convergence criterion has to judge.
    struct ScriptedOutputModel {
        script: Arc<Mutex<std::collections::VecDeque<Value>>>,
        last: Arc<Mutex<Value>>,
    }

    /// Computes `tanh(10 * in)` with its exact partial, which is the shipped
    /// `sidiode` forward branch with `ron = 0.1` and `ilimit = 1`.
    struct TanhModel;

    impl BreakpointModel {
        fn new() -> Self {
            Self {
                ports: vec![PortSpec::output("out", PortType::Voltage)],
                params: Vec::new(),
            }
        }
    }

    impl FailingModel {
        fn new() -> Self {
            Self {
                ports: vec![PortSpec {
                    name: "out".to_string(),
                    direction: PortDirection::Out,
                    default_type: PortType::Current,
                    allowed_types: vec![PortType::Current],
                    is_vector: false,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: String::new(),
                }],
                params: Vec::new(),
            }
        }
    }

    impl PhaseProbeModel {
        fn new(seen_phases: Arc<Mutex<Vec<EvaluationPhase>>>) -> Self {
            Self { seen_phases }
        }
    }

    impl EventOutputProbeModel {
        fn new(calls: Arc<Mutex<usize>>) -> Self {
            Self { calls }
        }
    }

    impl CodeModel for FailingModel {
        fn name(&self) -> &str {
            "failing_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Err(CmError::EvaluationError("intentional failure".to_string()))
        }
    }

    impl CodeModel for BreakpointModel {
        fn name(&self) -> &str {
            "breakpoint_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            ctx.set_output("out", 0.0);
            ctx.request_breakpoint(ctx.time + 1.0e-9);
            Ok(())
        }
    }

    impl CodeModel for FeedbackInverterModel {
        fn name(&self) -> &str {
            "feedback_inverter_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| {
                vec![
                    PortSpec::input("in", PortType::Digital),
                    PortSpec::output("out", PortType::Digital),
                ]
            })
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let value = ctx.input_digital("in").unwrap_or_default().invert();
            ctx.set_output_digital("out", value, 0.0);
            Ok(())
        }
    }

    impl CodeModel for EventOutputProbeModel {
        fn name(&self) -> &str {
            "event_output_probe_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| vec![PortSpec::output("out", PortType::Digital)])
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            *self
                .calls
                .lock()
                .expect("event output probe lock must not be poisoned") += 1;
            ctx.set_output_digital("out", DigitalValue::one(), 0.0);
            Ok(())
        }
    }

    impl CodeModel for PhaseProbeModel {
        fn name(&self) -> &str {
            "phase_probe_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| vec![PortSpec::output("out", PortType::Voltage)])
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            self.seen_phases
                .lock()
                .expect("phase probe lock must not be poisoned")
                .push(ctx.evaluation_phase());
            ctx.set_output("out", 0.0);
            Ok(())
        }
    }

    impl CodeModel for ScriptedOutputModel {
        fn name(&self) -> &str {
            "scripted_output_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| vec![PortSpec::output("out", PortType::Current)])
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let mut last = self.last.lock().expect("scripted output lock");
            if let Some(next) = self
                .script
                .lock()
                .expect("scripted output lock")
                .pop_front()
            {
                *last = next;
            }
            ctx.set_output("out", *last);
            Ok(())
        }
    }

    impl CodeModel for TanhModel {
        fn name(&self) -> &str {
            "tanh_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| {
                vec![
                    PortSpec::input("in", PortType::Voltage),
                    PortSpec::output("out", PortType::Current),
                ]
            })
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            let input = ctx.input("in");
            let value = (10.0 * input).tanh();
            ctx.set_output_with_partial("out", value, 10.0 * (1.0 - value * value));
            Ok(())
        }
    }

    fn scripted_output_instance(
        script: Arc<Mutex<std::collections::VecDeque<Value>>>,
    ) -> XspiceInstance {
        XspiceInstance::new(
            "Ascript",
            Arc::new(ScriptedOutputModel {
                script,
                last: Arc::new(Mutex::new(0.0)),
            }),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("scripted output instance should construct")
    }

    fn tanh_instance() -> XspiceInstance {
        XspiceInstance::new(
            "Atanh",
            Arc::new(TanhModel),
            vec![PortConnection::Analog(1), PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("tanh instance should construct")
    }

    /// One node, one code model, and the matrix a trial stamp needs.
    fn probe_bench(instance: XspiceInstance) -> (CircuitData, StaticMatrix, Vec<Value>) {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(instance);
        let matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        (circuit, matrix, vec![0.0])
    }

    /// One Newton probe at the fixed candidate time, exactly as the transient
    /// assembly takes one: evaluate, stamp, roll the instance image back.
    fn probe_at(
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltage: Value,
    ) {
        circuit
            .stamp_xspice_transient_trial(matrix, rhs, 1.0e-9, 1.0e-9, &[voltage])
            .expect("finite code-model outputs stamp");
    }

    #[test]
    fn a_transient_probe_is_measured_against_the_previous_probe_not_the_accepted_image() {
        let script = std::collections::VecDeque::from(vec![0.5, 0.5 + 1.0e-2, 0.5 + 1.0e-2]);
        let (mut circuit, mut matrix, mut rhs) =
            probe_bench(scripted_output_instance(Arc::new(Mutex::new(script))));
        let criteria = NonlinearConvergenceCriteria::default();

        probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
        assert!(
            circuit.xspice_converged(criteria),
            "the first probe at a candidate has no previous iterate and must \
             contribute no veto"
        );

        probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
        assert!(
            !circuit.xspice_converged(criteria),
            "an output that moved 1e-2 between consecutive probes has not \
             settled; reading the rolled-back instance image instead compares \
             the accepted point with itself and always says it has"
        );

        probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
        assert!(
            circuit.xspice_converged(criteria),
            "a probe that reproduced the previous probe's output has settled"
        );
    }

    #[test]
    fn an_output_that_oscillates_between_probes_is_never_declared_converged() {
        let script: std::collections::VecDeque<Value> =
            (0..8i32).map(|index| Value::from(index % 2)).collect();
        let (mut circuit, mut matrix, mut rhs) =
            probe_bench(scripted_output_instance(Arc::new(Mutex::new(script))));
        let criteria = NonlinearConvergenceCriteria::default();

        probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
        for probe in 2..=8 {
            probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
            assert!(
                !circuit.xspice_converged(criteria),
                "probe {probe} of an output alternating 0/1 must be refused, \
                 however many times the alternation repeats"
            );
        }
    }

    #[test]
    fn recording_probe_iterates_leaves_the_accepted_instance_image_untouched() {
        let script = std::collections::VecDeque::from(vec![0.25, 0.75, 1.25]);
        let (mut circuit, mut matrix, mut rhs) =
            probe_bench(scripted_output_instance(Arc::new(Mutex::new(script))));
        let at_rest = instance_addresses(&circuit);
        let mut accepted = Vec::new();
        circuit.xspice_instances[0].collect_output_iterate(&mut accepted);
        assert_eq!(accepted, vec![0.0], "nothing has been evaluated yet");

        for _ in 0..3 {
            probe_at(&mut circuit, &mut matrix, &mut rhs, 0.0);
        }

        assert_eq!(
            instance_addresses(&circuit),
            at_rest,
            "the iterate record must not keep a probe's instance alive: every \
             instance comes back as the allocation the trial captured"
        );
        let mut after = Vec::new();
        circuit.xspice_instances[0].collect_output_iterate(&mut after);
        assert_eq!(
            after,
            vec![0.0],
            "three probes moved the output to 1.25 and the accepted image must \
             still read the accepted value"
        );
        assert!(
            !circuit.xspice_converged(NonlinearConvergenceCriteria::default()),
            "the criterion must have seen the movement the accepted image does \
             not carry"
        );
    }

    #[test]
    fn a_tanh_code_model_certifies_at_its_ratcheted_probe_count() {
        // The deck this stands in for is the shipped `sidiode` configured as
        // tanh(10*v) — ron=0.1 (gon=10), ilimit=1 — loaded by a 1 ohm series
        // resistor from a 1 V rail, so the solved point satisfies
        // 1 - v = tanh(10 v). The probes below are that deck's Newton
        // sequence from the accepted point v = 0.
        //
        // Five probes is the ratchet: the criterion may certify no later than
        // this. Probes 2, 3 and 4 are refused on outputs that moved 1.23e-1,
        // 2.28e-2 and 1.20e-3 against tolerances of 8.45e-4, 8.67e-4 and
        // 8.69e-4, so every refusal is a model still moving, not a tolerance
        // set too fine. Probe 5 moves 3.6e-6 and is certified.
        let (mut circuit, mut matrix, mut rhs) = probe_bench(tanh_instance());
        let criteria = NonlinearConvergenceCriteria::default();

        let mut voltage: Value = 0.0;
        let mut certified_at = None;
        for probe in 1..=12usize {
            let output = (10.0 * voltage).tanh();
            let residual = 1.0 - voltage - output;
            let derivative = -1.0 - 10.0 * (1.0 - output * output);
            voltage -= residual / derivative;

            probe_at(&mut circuit, &mut matrix, &mut rhs, voltage);
            if probe > 1 && circuit.xspice_converged(criteria) {
                certified_at = Some(probe);
                break;
            }
        }

        assert_eq!(
            certified_at,
            Some(5),
            "the tanh model's outputs must stop moving by the fifth probe; a \
             later count is this criterion spending Newton iterations on a \
             model that has already settled"
        );
    }

    fn output_instance(port_type: PortType, connection: PortConnection) -> XspiceInstance {
        XspiceInstance::new(
            "Aout",
            Arc::new(OutputModel::new(port_type)),
            vec![connection],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("output instance should construct")
    }

    fn failing_instance() -> XspiceInstance {
        XspiceInstance::new(
            "Afail",
            Arc::new(FailingModel::new()),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("failing instance should construct")
    }

    fn breakpoint_instance() -> XspiceInstance {
        XspiceInstance::new(
            "Abreak",
            Arc::new(BreakpointModel::new()),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("breakpoint instance should construct")
    }

    fn feedback_inverter_instance() -> XspiceInstance {
        XspiceInstance::new(
            "Afb",
            Arc::new(FeedbackInverterModel),
            vec![PortConnection::Digital(1), PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("feedback inverter instance should construct")
    }

    fn event_output_probe_instance(calls: Arc<Mutex<usize>>) -> XspiceInstance {
        XspiceInstance::new(
            "Aprobe",
            Arc::new(EventOutputProbeModel::new(calls)),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("event output probe instance should construct")
    }

    fn phase_probe_instance(seen_phases: Arc<Mutex<Vec<EvaluationPhase>>>) -> XspiceInstance {
        XspiceInstance::new(
            "Aphase",
            Arc::new(PhaseProbeModel::new(seen_phases)),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("phase probe instance should construct")
    }

    #[test]
    fn add_xspice_instance_caches_event_driven_presence() {
        let mut circuit = CircuitData::new();
        assert!(!circuit.has_xspice_event_driven_devices());

        circuit.add_xspice_instance(output_instance(
            PortType::Voltage,
            PortConnection::Analog(1),
        ));
        assert!(!circuit.has_xspice_event_driven_devices());
        assert!(
            !circuit.has_event_driven_boundaries(),
            "an analog-only code model does not step the solution at a digital edge"
        );

        circuit.add_xspice_instance(output_instance(
            PortType::Digital,
            PortConnection::Digital(2),
        ));
        assert!(circuit.has_xspice_event_driven_devices());
        assert!(
            circuit.has_event_driven_boundaries(),
            "an event-driven code model is the XSPICE half of the recovery-guard classification"
        );
        assert_eq!(
            circuit.xspice_event_node_matrix_rows().collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn fill_xspice_digital_snapshot_reuses_buffer_and_sorts_nodes() {
        let mut circuit = CircuitData::new();
        let event_values = circuit.scheduler.xspice_event_values.make_mut();
        event_values.digital_values.insert(3, DigitalValue::one());
        event_values.digital_values.insert(1, DigitalValue::zero());

        let mut snapshot = Vec::with_capacity(8);
        let capacity = snapshot.capacity();
        circuit.fill_xspice_digital_snapshot(&mut snapshot);

        assert_eq!(
            snapshot,
            vec![(1, DigitalValue::zero()), (3, DigitalValue::one())]
        );
        assert_eq!(snapshot.capacity(), capacity);
    }

    #[test]
    fn evaluate_xspice_reports_model_errors_without_stamping_stale_outputs() {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(failing_instance());

        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[0.0], AnalysisType::Transient);
        let err = circuit
            .take_xspice_evaluation_error()
            .expect("legacy engine-facing XSPICE evaluation must record model errors");

        assert!(err.contains("Afail"));
        assert!(err.contains("intentional failure"));
    }

    /// An event that has to pass through every gate of a zero-delay chain
    /// changes outputs in one pass per gate, as many passes as the circuit
    /// has event outputs, within ngspice's `max_event_passes` (one more) and
    /// refused under any smaller bound. The gates are registered from the
    /// far end, so a pass, which runs them in registration order, moves the
    /// change one gate on.
    #[test]
    fn a_zero_delay_chain_through_every_output_settles_within_the_passes() {
        let mut circuit = zero_delay_chain();
        circuit
            .try_evaluate_xspice_with_analysis(0.0, 1e-9, &[], AnalysisType::Transient)
            .expect("a chain without a loop settles");
        assert_eq!(
            circuit
                .scheduler
                .xspice_event_values
                .digital_values
                .get(&(CHAIN_GATES + 1)),
            Some(&DigitalValue::zero()),
            "the change reached the end of the chain"
        );
    }

    /// `.options maxevtiter` is the bound instead, and the refusal says so:
    /// the chain's eight changing passes and the quiet one after them settle
    /// under nine, and are refused under eight, as ngspice refuses them.
    #[test]
    fn maxevtiter_bounds_a_settle_in_place_of_the_circuits_outputs() {
        let mut circuit = zero_delay_chain();
        circuit.scheduler.xspice_max_event_passes = Some(9);
        circuit
            .try_evaluate_xspice_with_analysis(0.0, 1e-9, &[], AnalysisType::Transient)
            .expect("nine passes are within maxevtiter=9");

        let mut circuit = zero_delay_chain();
        circuit.scheduler.xspice_max_event_passes = Some(8);
        assert!(
            circuit
                .try_evaluate_xspice_with_analysis(0.0, 1e-9, &[], AnalysisType::Transient)
                .is_err()
        );
        let err = circuit
            .take_xspice_evaluation_error()
            .expect("the refusal is reported");
        assert!(
            err.contains("within 8 passes (.options maxevtiter) after 8 passes"),
            "{err}"
        );
    }

    const CHAIN_GATES: usize = 8;

    /// Eight zero-delay inverters registered from the far end, so each pass
    /// moves a change one gate on, with a change due at the chain's input.
    fn zero_delay_chain() -> CircuitData {
        const GATES: usize = CHAIN_GATES;
        let mut circuit = CircuitData::new();
        for node in 0..=GATES {
            circuit.get_or_create_node(&format!("n{node}"));
        }
        for gate in (1..=GATES).rev() {
            let mut instance = XspiceInstance::new(
                format!("Ainv{gate}"),
                Arc::new(crate::xspice::models::DigitalInverter),
                vec![
                    PortConnection::Digital(gate),
                    PortConnection::Digital(gate + 1),
                ],
                &[("rise_delay".into(), 0.0), ("fall_delay".into(), 0.0)],
                &[],
                &[],
                &[],
            )
            .expect("an inverter");
            instance.init().expect("an inverter initializes");
            circuit.add_xspice_instance(instance);
        }
        circuit.scheduler.xspice_event_queue.make_mut().schedule(
            0.0,
            1,
            "in",
            "Asource",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );
        circuit
    }

    #[test]
    fn evaluate_xspice_reports_nonsettling_zero_delay_event_network() {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("out");
        circuit.add_xspice_instance(feedback_inverter_instance());
        assert!(circuit.has_xspice_event_driven_devices());

        let result =
            circuit.try_evaluate_xspice_with_analysis(0.0, 1e-9, &[], AnalysisType::Transient);
        assert!(
            result.is_err(),
            "expected event iteration failure, got {result:?}"
        );
        let err = circuit
            .take_xspice_evaluation_error()
            .expect("non-settling XSPICE event networks must be reported");

        assert!(err.contains("event network did not settle"), "{err}");
        assert!(
            err.contains("within 2 passes (its event outputs and one more"),
            "the ceiling that tripped must be named: {err}"
        );
        assert!(
            err.contains("Afb.out fired"),
            "the diagnostic must name the driver that would not quiet: {err}"
        );
    }

    #[test]
    fn event_scheduler_does_not_refire_output_only_models_after_own_output_change() {
        let calls = Arc::new(Mutex::new(0usize));
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("out");
        circuit.add_xspice_instance(event_output_probe_instance(Arc::clone(&calls)));

        circuit
            .try_evaluate_xspice_with_analysis(0.0, 1e-9, &[], AnalysisType::Transient)
            .expect("output-only event model should settle after seeding its output");

        assert_eq!(
            *calls
                .lock()
                .expect("event output probe lock must not be poisoned"),
            1,
            "output-only event model must not be re-fired by its own output node"
        );
    }

    #[test]
    fn stamp_xspice_skips_out_of_range_current_output_without_panicking() {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(output_instance(
            PortType::Current,
            PortConnection::Analog(2),
        ));
        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[0.0], AnalysisType::Transient);

        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];

        let result = catch_unwind(AssertUnwindSafe(|| {
            circuit
                .stamp_xspice(&mut matrix, &mut rhs)
                .expect("finite code-model outputs stamp");
        }));

        result.expect("out-of-range XSPICE output node must not panic");
        assert_eq!(rhs, vec![0.0]);
    }

    /// A non-finite code-model output is a rejectable iterate for the instance
    /// that produced it, not a term quietly dropped from the Newton system.
    ///
    /// Before this, `stamp_xspice` returned `()`: the NaN current reached the
    /// right-hand side and the solve carried it, and a NaN *partial* was
    /// dropped from the Jacobian so the system solved was not the one the
    /// model described. The classification is the same one every other device
    /// route got in R1.14 — cut the timestep or step the sources — because a
    /// code model's output is a function of the control inputs the solver
    /// handed it, exactly as `ln(V(p,n)+0.1)` is inside a Verilog-A module.
    #[test]
    fn a_non_finite_xspice_output_refuses_the_stamp_naming_the_instance_and_port() {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(
            XspiceInstance::new(
                "Anan",
                Arc::new(NonFiniteOutputModel::new(PortType::Current)),
                vec![PortConnection::Analog(1)],
                &[],
                &[],
                &[],
                &[],
            )
            .expect("non-finite output instance should construct"),
        );
        circuit.evaluate_xspice_with_analysis(1.0e-9, 1.0e-9, &[0.0], AnalysisType::Transient);

        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];
        let error = circuit
            .stamp_xspice(&mut matrix, &mut rhs)
            .expect_err("a non-finite code-model output must refuse the point");

        let crate::device::StampError::NonFiniteTrial(trial) = &error else {
            panic!("a non-finite code-model output must be a rejectable trial: {error}");
        };
        assert_eq!(trial.instance, "Anan");
        assert!(
            trial.detail.contains("Anan") && trial.detail.contains("'out'"),
            "the refusal must name the instance and the port: {}",
            trial.detail
        );
        assert!(
            rhs.iter().all(|value| value.is_finite()),
            "the refused contribution must not have reached the right-hand side: {rhs:?}"
        );
    }

    /// The same class on the other path a code-model output takes into the
    /// solver: projection of an ideal voltage output into the candidate.
    #[test]
    fn a_non_finite_xspice_output_refuses_its_projection_into_the_candidate() {
        let mut instance = XspiceInstance::new(
            "Anan",
            Arc::new(NonFiniteOutputModel::new(PortType::Voltage)),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("non-finite output instance should construct");
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("out");
        let branch = circuit.allocate_branch_named("Anan#out");
        instance
            .set_output_branch(0, branch)
            .expect("test instance should accept branch assignment");
        circuit.add_xspice_instance(instance);

        let mut solution = vec![0.0; circuit.matrix_size()];
        circuit.evaluate_xspice_with_analysis(1.0e-9, 1.0e-9, &solution, AnalysisType::Transient);
        let num_nodes = circuit.num_nodes;
        let (rollback, refusal) =
            circuit.project_xspice_voltage_outputs(&mut solution, num_nodes, Some(2.5e-9));

        let error = refusal.expect_err("a non-finite projected output must refuse");
        assert!(
            error.to_string().contains("Anan") && error.to_string().contains("'out'"),
            "the refusal must name the instance and the port: {error}"
        );
        // Both shipped callers are acceptance paths. Calling the accepted
        // point "a trial iterate" sends the reader looking for a cut step.
        assert!(
            error.to_string().contains("at the accepted point t=2.5")
                && !error.to_string().contains("trial iterate"),
            "an acceptance-path refusal must name the accepted point: {error}"
        );
        let (trial_rollback, trial_refusal) =
            circuit.project_xspice_voltage_outputs(&mut solution, num_nodes, None);
        let trial_error = trial_refusal.expect_err("a non-finite projected output must refuse");
        assert!(
            trial_error.to_string().contains("at a trial iterate"),
            "a trial-phase refusal still names the iterate: {trial_error}"
        );
        assert!(
            trial_rollback.is_empty(),
            "nothing may have been written for the refused port: {trial_rollback:?}"
        );
        assert!(
            rollback.is_empty(),
            "nothing may have been written for the refused port: {rollback:?}"
        );
        assert!(
            solution.iter().all(|value| value.is_finite()),
            "the candidate must not hold a non-finite projection: {solution:?}"
        );
    }

    #[test]
    fn accepted_xspice_timestep_exposes_requested_breakpoints() {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(breakpoint_instance());

        circuit
            .accept_xspice_transient_timestep_with_coefficients(
                2.0e-9,
                1.0e-9,
                &[0.0],
                XspiceCompanionPolicy {
                    coefficients:
                        &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
            )
            .unwrap();

        let breakpoints = circuit.take_xspice_requested_breakpoints();
        assert_eq!(breakpoints.len(), 1);
        assert!((breakpoints[0] - 3.0e-9).abs() < 1.0e-21);
        assert!(circuit.take_xspice_requested_breakpoints().is_empty());
    }

    #[test]
    fn transient_trial_and_acceptance_expose_xspice_evaluation_phase() {
        let seen_phases = Arc::new(Mutex::new(Vec::new()));
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(phase_probe_instance(Arc::clone(&seen_phases)));
        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];

        circuit
            .stamp_xspice_transient_trial(&mut matrix, &mut rhs, 1.0e-9, 1.0e-9, &[0.0])
            .expect("finite code-model outputs stamp");
        circuit
            .accept_xspice_transient_timestep_with_coefficients(
                1.0e-9,
                1.0e-9,
                &[0.0],
                XspiceCompanionPolicy {
                    coefficients:
                        &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
            )
            .unwrap();

        assert_eq!(
            *seen_phases
                .lock()
                .expect("phase probe lock must not be poisoned"),
            vec![
                EvaluationPhase::RollbackableProbe,
                EvaluationPhase::AcceptedStep
            ],
            "code models must be able to distinguish rollbackable trial evaluation from accepted-step evaluation"
        );
    }

    #[test]
    fn stamp_xspice_skips_out_of_range_voltage_branch_without_panicking() {
        let mut instance = output_instance(PortType::Voltage, PortConnection::Analog(1));
        instance
            .set_output_branch(0, 8)
            .expect("test instance should accept branch assignment");

        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.add_xspice_instance(instance);
        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[0.0], AnalysisType::Transient);

        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];

        let result = catch_unwind(AssertUnwindSafe(|| {
            circuit
                .stamp_xspice(&mut matrix, &mut rhs)
                .expect("finite code-model outputs stamp");
        }));

        result.expect("out-of-range XSPICE branch row must not panic");
        assert_eq!(rhs, vec![0.0]);
    }

    #[test]
    fn project_xspice_voltage_outputs_updates_accepted_solution() {
        let mut instance = output_instance(PortType::Voltage, PortConnection::Analog(1));
        let mut circuit = CircuitData::new();
        let out_node = circuit.get_or_create_node("out");
        let branch = circuit.allocate_branch_named("Aout#out");
        instance
            .set_output_branch(0, branch)
            .expect("test instance should accept branch assignment");
        circuit.add_xspice_instance(instance);

        let mut solution = vec![0.0; circuit.matrix_size()];
        circuit.evaluate_xspice_with_analysis(1.0e-9, 1.0e-9, &solution, AnalysisType::Transient);
        let num_nodes = circuit.num_nodes;
        let _ = circuit.project_xspice_voltage_outputs(&mut solution, num_nodes, Some(1.0e-9));

        assert_eq!(solution[out_node - 1], 1.0);
    }

    #[test]
    fn projecting_a_projected_differential_pair_moves_nothing() {
        // A gain block's %vd output pair at a sigma-delta integrator's first
        // accepted step. Its solved difference and the model's value differ by
        // a rounding tie: half the correction on each node moved both by one
        // unit in the last place, the rounded difference landed as far off on
        // the other side, and each projection undid the last one.
        let value = 0.003999962981963915;
        let solved = vec![0.001999981490981966, -0.0019999814909819483];
        let tie = vec![0.0019999814909819665, -0.0019999814909819487];
        for start in [solved, tie] {
            let mut solution = start.clone();
            let mut rollback = Vec::new();
            project_voltage_pair(&mut solution, 1, 2, value, &mut rollback);
            assert_eq!(
                (solution.clone(), rollback.len()),
                (start, 0),
                "a pair one rounding tie from its value is as close as the split \
                 can bring it; moving it only flips the tie"
            );
        }

        // A real correction is still split evenly between the two nodes, and
        // projecting the result again writes nothing.
        let mut solution = vec![0.25, 0.25];
        let mut rollback = Vec::new();
        project_voltage_pair(&mut solution, 1, 2, 2.0, &mut rollback);
        assert_eq!(solution, vec![1.25, -0.75]);
        assert_eq!(rollback, vec![(0, 0.25), (1, 0.25)]);
        project_voltage_pair(&mut solution, 1, 2, 2.0, &mut rollback);
        assert_eq!(rollback.len(), 2, "a projected pair projects to itself");
    }

    #[test]
    fn stamp_xspice_voltage_output_linearizes_control_input_into_branch_equation() {
        let mut instance = XspiceInstance::new(
            "Actrl",
            Arc::new(ControlledVoltageModel::new()),
            vec![PortConnection::Analog(1), PortConnection::Analog(2)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("controlled voltage instance should construct");

        let mut circuit = CircuitData::new();
        let in_node = circuit.get_or_create_node("in");
        let out_node = circuit.get_or_create_node("out");
        let branch = circuit.allocate_branch_named("Actrl#out");
        instance
            .set_output_branch(1, branch)
            .expect("test instance should accept branch assignment");
        circuit.add_xspice_instance(instance);

        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[0.0, 0.0], AnalysisType::DcOp);
        let in_row = in_node - 1;
        let out_row = out_node - 1;
        let branch_row = circuit.get_branch_matrix_index(branch) - 1;
        let mut matrix = StaticMatrix::from_triplets(
            circuit.matrix_size(),
            circuit.matrix_size(),
            &[
                (in_row, in_row, 0.0),
                (out_row, branch_row, 0.0),
                (branch_row, in_row, 0.0),
                (branch_row, out_row, 0.0),
            ],
        )
        .expect("test matrix should construct");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        matrix.add(in_row, in_row, 1.0);
        rhs[in_row] = 3.0;
        circuit
            .stamp_xspice(&mut matrix, &mut rhs)
            .expect("finite code-model outputs stamp");

        let solution = matrix.solve(&rhs).expect("linearized matrix solves");
        assert!(
            (solution[out_row] - 7.0).abs() < 1.0e-12,
            "controlled voltage output should solve from linearized input partial, got {:?}",
            solution
        );
    }

    #[test]
    fn stamp_xspice_explicit_current_output_ignores_voltage_output_direct_partial_conductance() {
        let mut model = ControlledVoltageModel::new();
        model.ports[1].allowed_types = vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
        ];
        let instance = XspiceInstance::new(
            "Actrl",
            Arc::new(model),
            vec![
                PortConnection::Analog(1),
                PortConnection::CurrentOutput { pos: 2, neg: 0 },
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("controlled voltage output should accept explicit current output");

        let mut circuit = CircuitData::new();
        let in_node = circuit.get_or_create_node("in");
        let out_node = circuit.get_or_create_node("out");
        circuit.add_xspice_instance(instance);

        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[3.0, 0.0], AnalysisType::DcOp);
        let in_row = in_node - 1;
        let out_row = out_node - 1;
        let mut matrix = StaticMatrix::from_triplets(
            circuit.matrix_size(),
            circuit.matrix_size(),
            &[
                (in_row, in_row, 0.0),
                (out_row, out_row, 0.0),
                (out_row, in_row, 0.0),
            ],
        )
        .expect("test matrix should construct");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        matrix.add(in_row, in_row, 1.0);
        rhs[in_row] = 3.0;
        matrix.add(out_row, out_row, 1.0);
        circuit
            .stamp_xspice(&mut matrix, &mut rhs)
            .expect("finite code-model outputs stamp");

        let solution = matrix.solve(&rhs).expect("linearized matrix solves");
        assert!(
            (solution[out_row] + 7.0).abs() < 1.0e-12,
            "explicit current output should stamp only controlled current, got {:?}",
            solution
        );
    }

    #[test]
    fn stamp_xspice_voltage_output_linearizes_vector_control_input_into_branch_equation() {
        let mut instance = XspiceInstance::new(
            "Avecctrl",
            Arc::new(VectorControlledVoltageModel::new()),
            vec![
                PortConnection::AnalogVector(vec![1, 2]),
                PortConnection::Analog(3),
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("vector-controlled voltage instance should construct");

        let mut circuit = CircuitData::new();
        let in0_node = circuit.get_or_create_node("in0");
        let in1_node = circuit.get_or_create_node("in1");
        let out_node = circuit.get_or_create_node("out");
        let branch = circuit.allocate_branch_named("Avecctrl#out");
        instance
            .set_output_branch(1, branch)
            .expect("test instance should accept branch assignment");
        circuit.add_xspice_instance(instance);

        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[0.0, 2.0, 0.0], AnalysisType::DcOp);
        let in0_row = in0_node - 1;
        let in1_row = in1_node - 1;
        let out_row = out_node - 1;
        let branch_row = circuit.get_branch_matrix_index(branch) - 1;
        let mut matrix = StaticMatrix::from_triplets(
            circuit.matrix_size(),
            circuit.matrix_size(),
            &[
                (in0_row, in0_row, 0.0),
                (in1_row, in1_row, 0.0),
                (out_row, branch_row, 0.0),
                (branch_row, in1_row, 0.0),
                (branch_row, out_row, 0.0),
            ],
        )
        .expect("test matrix should construct");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        matrix.add(in0_row, in0_row, 1.0);
        matrix.add(in1_row, in1_row, 1.0);
        rhs[in1_row] = 2.0;
        circuit
            .stamp_xspice(&mut matrix, &mut rhs)
            .expect("finite code-model outputs stamp");

        let solution = matrix.solve(&rhs).expect("linearized matrix solves");
        assert!(
            (solution[out_row] - 7.0).abs() < 1.0e-12,
            "controlled voltage output should solve from linearized vector input partial, got {:?}",
            solution
        );
    }

    #[test]
    fn stamp_xspice_vector_voltage_output_linearizes_each_output_element() {
        let mut instance = XspiceInstance::new(
            "Avecout",
            Arc::new(VectorOutputControlledVoltageModel::new()),
            vec![
                PortConnection::AnalogVector(vec![1, 2]),
                PortConnection::AnalogVector(vec![3, 4]),
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("vector-output controlled voltage instance should construct");

        let mut circuit = CircuitData::new();
        let in0_node = circuit.get_or_create_node("in0");
        let in1_node = circuit.get_or_create_node("in1");
        let out0_node = circuit.get_or_create_node("out0");
        let out1_node = circuit.get_or_create_node("out1");
        let out0_branch = circuit.allocate_branch_named("Avecout#out[0]");
        let out1_branch = circuit.allocate_branch_named("Avecout#out[1]");
        instance
            .set_output_vector_branch(1, 0, out0_branch)
            .expect("test instance should accept out[0] branch assignment");
        instance
            .set_output_vector_branch(1, 1, out1_branch)
            .expect("test instance should accept out[1] branch assignment");
        circuit.add_xspice_instance(instance);

        circuit.evaluate_xspice_with_analysis(0.0, 1e-9, &[1.0, 2.0, 0.0, 0.0], AnalysisType::DcOp);
        let in0_row = in0_node - 1;
        let in1_row = in1_node - 1;
        let out0_row = out0_node - 1;
        let out1_row = out1_node - 1;
        let out0_branch_row = circuit.get_branch_matrix_index(out0_branch) - 1;
        let out1_branch_row = circuit.get_branch_matrix_index(out1_branch) - 1;
        let mut matrix = StaticMatrix::from_triplets(
            circuit.matrix_size(),
            circuit.matrix_size(),
            &[
                (in0_row, in0_row, 0.0),
                (in1_row, in1_row, 0.0),
                (out0_row, out0_branch_row, 0.0),
                (out1_row, out1_branch_row, 0.0),
                (out0_branch_row, in0_row, 0.0),
                (out1_branch_row, in1_row, 0.0),
                (out0_branch_row, out0_row, 0.0),
                (out1_branch_row, out1_row, 0.0),
            ],
        )
        .expect("test matrix should construct");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        matrix.add(in0_row, in0_row, 1.0);
        matrix.add(in1_row, in1_row, 1.0);
        rhs[in0_row] = 1.0;
        rhs[in1_row] = 2.0;
        circuit
            .stamp_xspice(&mut matrix, &mut rhs)
            .expect("finite code-model outputs stamp");

        let solution = matrix.solve(&rhs).expect("linearized matrix solves");
        assert!(
            (solution[out0_row] - 3.0).abs() < 1.0e-12,
            "out[0] should solve from its own vector input partial, got {:?}",
            solution
        );
        assert!(
            (solution[out1_row] - 7.0).abs() < 1.0e-12,
            "out[1] should solve from its own vector input partial, got {:?}",
            solution
        );
    }

    //=========================================================================
    // Rollback exactness for the shared instance list
    //=========================================================================
    //
    // Sharing an instance with its rollback snapshot is only sound if the
    // restored deck is the captured deck. These check something stronger than
    // equal values: that every restored instance is the *same allocation* the
    // capture took. Identity implies equality across all forty-odd context
    // fields at once, and unlike a field-by-field comparison it cannot fall out
    // of date when a field is added.
    //
    // The captured snapshot stays alive until each assertion runs, so no
    // captured address can be recycled underneath one.

    /// A gate whose output is a pure function of its digital input, i.e. one
    /// the settle dispatch may skip while its input net is quiet.
    struct QuietGateModel;

    impl CodeModel for QuietGateModel {
        fn name(&self) -> &str {
            "quiet_gate_model"
        }

        fn ports(&self) -> &[PortSpec] {
            use std::sync::OnceLock;
            static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
            PORTS.get_or_init(|| {
                vec![
                    PortSpec::input("in", PortType::Digital),
                    PortSpec::output("out", PortType::Digital),
                ]
            })
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }
    }

    fn quiet_gate_instance(name: &str, input: NodeId, output: NodeId) -> XspiceInstance {
        XspiceInstance::new(
            name,
            Arc::new(QuietGateModel),
            vec![
                PortConnection::Digital(input),
                PortConnection::Digital(output),
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("quiet gate instance should construct")
    }

    /// Event-pure gates alongside a model that moves on time rather than on
    /// input events, which is the asymmetry the guards have to survive.
    fn mixed_event_and_time_driven_circuit() -> CircuitData {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.get_or_create_node("n2");
        circuit.get_or_create_node("n3");
        circuit.add_xspice_instance(quiet_gate_instance("Ag0", 1, 2));
        circuit.add_xspice_instance(quiet_gate_instance("Ag1", 2, 3));
        // Requests a breakpoint and drives an analog output on every
        // evaluation, with no event input to go quiet.
        circuit.add_xspice_instance(breakpoint_instance());
        circuit.add_xspice_instance(quiet_gate_instance("Ag2", 3, 1));
        circuit
    }

    fn instance_addresses(circuit: &CircuitData) -> Vec<*const XspiceInstance> {
        circuit
            .xspice_instances
            .iter()
            .map(|instance| std::ptr::from_ref(&**instance))
            .collect()
    }

    /// Drive one instance the way the settle loop does, which is what moves its
    /// context time and leaves it owing an advance.
    fn evaluate_instance_at(circuit: &mut CircuitData, index: usize, time: Value) {
        circuit.xspice_instances[index]
            .make_mut()
            .evaluate(
                time,
                1.0e-9,
                AnalysisType::Transient,
                EvaluationPhase::RollbackableProbe,
            )
            .expect("the test models evaluate cleanly");
    }

    fn instance_time(circuit: &CircuitData, index: usize) -> Value {
        circuit.xspice_instances[index]
            .checkpoint_state()
            .context
            .time
    }

    #[test]
    fn a_restored_attempt_returns_the_exact_instance_allocations_it_captured() {
        let mut circuit = mixed_event_and_time_driven_circuit();
        let captured = circuit.transient_trial_state_snapshot();
        let at_capture = instance_addresses(&circuit);

        // A rejected attempt writes through some instances and not others.
        evaluate_instance_at(&mut circuit, 0, 8.0e-9);
        circuit.xspice_instances[2].make_mut().accept_timestep();

        let during_attempt = instance_addresses(&circuit);
        assert_ne!(
            during_attempt[0], at_capture[0],
            "a write must copy away from the captured allocation, or the \
             snapshot is observing the attempt and this test proves nothing"
        );
        assert_ne!(during_attempt[2], at_capture[2]);
        assert_eq!(
            during_attempt[1], at_capture[1],
            "an instance nothing wrote to must still be shared with the capture"
        );
        assert_eq!(during_attempt[3], at_capture[3]);

        circuit.restore_nonlinear_state(captured);

        assert_eq!(
            instance_addresses(&circuit),
            at_capture,
            "every instance — written during the attempt or not — must come \
             back as the allocation the capture took"
        );
        assert_eq!(
            instance_time(&circuit, 0),
            0.0,
            "the written instance must read as it did before the attempt"
        );
    }

    #[test]
    fn repeated_reject_cycles_and_an_interleaved_merit_checkpoint_do_not_drift() {
        let mut circuit = mixed_event_and_time_driven_circuit();
        let at_step_start = instance_addresses(&circuit);

        for round in 0..5usize {
            let attempt = circuit.transient_trial_state_snapshot();

            // Rotate which instances the attempt disturbs, so no single
            // instance is always the untouched one.
            let first = round % circuit.xspice_instances.len();
            let attempt_time = 1.0e-9 * (round + 1) as Value;
            evaluate_instance_at(&mut circuit, first, attempt_time);

            // A merit checkpoint nested inside the attempt, taken and rolled
            // back the way a line search does.
            let merit = circuit.nonlinear_state_snapshot();
            let second = (round + 2) % circuit.xspice_instances.len();
            evaluate_instance_at(&mut circuit, second, 9.0e-8);
            circuit.restore_nonlinear_state(merit);
            assert_eq!(
                instance_time(&circuit, second),
                if second == first { attempt_time } else { 0.0 },
                "round {round}: a rejected merit probe must restore the \
                 attempt's state, not the step's"
            );

            circuit.restore_nonlinear_state(attempt);
            assert_eq!(
                instance_addresses(&circuit),
                at_step_start,
                "round {round}: repeated attempt/reject cycles must keep \
                 landing on the same allocations, with no drift"
            );
        }
    }

    #[test]
    fn refreshing_a_reused_snapshot_recaptures_the_live_instances() {
        let mut circuit = mixed_event_and_time_driven_circuit();
        let mut reused = circuit.transient_trial_state_snapshot();

        // An accepted step moves the deck on; the reused buffer must follow it
        // rather than keep pinning the state it first captured.
        evaluate_instance_at(&mut circuit, 1, 3.0e-9);
        circuit.refresh_transient_trial_state_snapshot(&mut reused);
        let after_refresh = instance_addresses(&circuit);

        // A later attempt is rejected off that refreshed base.
        evaluate_instance_at(&mut circuit, 1, 5.0e-9);
        circuit.restore_nonlinear_state(reused);

        assert_eq!(
            instance_addresses(&circuit),
            after_refresh,
            "a refreshed snapshot must roll back to the state it was \
             refreshed from, not to the state it was first captured from"
        );
        assert_eq!(
            instance_time(&circuit, 1),
            3.0e-9,
            "the refresh is the new rollback base"
        );
    }

    #[test]
    fn a_time_driven_model_is_never_treated_as_quiet() {
        let mut circuit = mixed_event_and_time_driven_circuit();
        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];
        circuit
            .stamp_xspice_transient_trial(&mut matrix, &mut rhs, 1.0e-9, 1.0e-9, &[0.0, 0.0, 0.0])
            .expect("finite code-model outputs stamp");
        circuit
            .accept_xspice_transient_timestep_with_coefficients(
                2.0e-9,
                1.0e-9,
                &[0.0, 0.0, 0.0],
                XspiceCompanionPolicy {
                    coefficients:
                        &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
            )
            .unwrap();

        // The breakpoint sweep skips an instance whose queue is empty. A model
        // that requests one on every evaluation must not be swept past.
        let breakpoints = circuit.take_xspice_requested_breakpoints();
        assert_eq!(
            breakpoints.len(),
            1,
            "the time-driven model's breakpoint request must survive a sweep \
             that skips the quiet gates around it"
        );
        assert!((breakpoints[0] - 3.0e-9).abs() < 1.0e-21);

        // Its accept moved it, so the accept sweep must not have judged it a
        // no-op either.
        assert!(
            circuit.xspice_instances[2].accept_timestep_is_noop(),
            "having been advanced, a further advance would now be a no-op"
        );
    }

    #[test]
    fn the_accept_sweep_only_skips_an_advance_that_would_write_nothing() {
        let mut circuit = mixed_event_and_time_driven_circuit();

        // Freshly built: nothing has evaluated, so nothing is owed an advance.
        for instance in &circuit.xspice_instances {
            assert!(
                instance.accept_timestep_is_noop(),
                "a freshly built instance has nothing to advance"
            );
        }

        // Move an instance's time forward the way an evaluation does, and the
        // guard must stop claiming the advance is free.
        evaluate_instance_at(&mut circuit, 0, 7.0e-9);
        assert!(
            !circuit.xspice_instances[0].accept_timestep_is_noop(),
            "an instance whose time moved is owed an advance"
        );

        // Hold a capture across the sweep, so an instance the sweep writes to
        // has to copy away from it and an instance it skips does not. Without
        // a live snapshot every instance is unshared and the sweep would
        // write in place either way, proving nothing.
        let captured = circuit.transient_trial_state_snapshot();
        let at_capture = instance_addresses(&circuit);

        circuit.accept_xspice_timestep();
        assert_ne!(
            std::ptr::from_ref(&*circuit.xspice_instances[0]),
            at_capture[0],
            "the owed advance must actually have been performed"
        );
        assert_eq!(
            std::ptr::from_ref(&*circuit.xspice_instances[1]),
            at_capture[1],
            "an instance owed nothing must be left untouched by the sweep"
        );
        assert!(
            circuit.xspice_instances[0].accept_timestep_is_noop(),
            "and once performed, the same advance is a no-op again"
        );

        // The skipped instances are still the captured allocations, so the
        // sweep costs one copy rather than four.
        circuit.restore_nonlinear_state(captured);
        assert_eq!(instance_addresses(&circuit), at_capture);
        assert_eq!(
            instance_time(&circuit, 0),
            7.0e-9,
            "and the accept is rolled back with everything else"
        );
    }

    //=========================================================================
    // Rollback exactness for the shared event world
    //=========================================================================
    //
    // D5 clause 1 says a rejected step rolls the event world back completely,
    // and the mechanism is that the value maps and the scheduler ride inside
    // `NonlinearDeviceStateSnapshot`. Sharing them behind an `Arc` must not
    // weaken that: the restored world has to be the captured world, value for
    // value and event for event.
    //
    // These check both halves. Identity — the restored handles are the
    // captured allocations — and content against an eager deep clone taken
    // before the attempt, which is the image the copy-at-capture code
    // produced. The scheduler has no `PartialEq`, so its content oracle is its
    // `Debug` rendering, which walks every kernel field: the future tier, all
    // four slot queues, the sequence counter, `current_tick`, the started
    // flag, the per-slot delta and event counts, the activation counts, and
    // the per-driver supersede index. All of them are `BTreeMap`s, so the
    // rendering is ordered and comparing it is exact rather than incidental.

    /// Both event-world allocations the circuit currently points at.
    fn event_world_addresses(
        circuit: &CircuitData,
    ) -> (
        *const crate::xspice::XspiceEventValues,
        *const crate::xspice::XspiceEventScheduler,
    ) {
        (
            std::ptr::from_ref(&*circuit.scheduler.xspice_event_values),
            std::ptr::from_ref(&*circuit.scheduler.xspice_event_queue),
        )
    }

    /// The captured world's content, as an eager deep copy plus the
    /// scheduler's full structural rendering.
    fn event_world_image(circuit: &CircuitData) -> (crate::xspice::XspiceEventValues, String) {
        (
            (*circuit.scheduler.xspice_event_values).clone(),
            format!("{:?}", *circuit.scheduler.xspice_event_queue),
        )
    }

    /// Two chained event models that actually drive the queue: a probe that
    /// emits a digital one on every evaluation, and an inverter that answers
    /// it, so a settle pass schedules, drains, resolves and supersedes.
    fn event_active_circuit() -> CircuitData {
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("n1");
        circuit.get_or_create_node("n2");
        circuit.add_xspice_instance(event_output_probe_instance(Arc::new(Mutex::new(0))));
        circuit.add_xspice_instance(feedback_inverter_instance());
        circuit
    }

    /// Run the settle loop the way a transient trial does.
    fn settle_at(circuit: &mut CircuitData, time: Value) {
        circuit
            .try_evaluate_xspice_with_analysis(time, 1.0e-9, &[0.0, 0.0], AnalysisType::Transient)
            .expect("the event models settle");
    }

    #[test]
    fn a_restored_attempt_returns_the_exact_event_world_it_captured() {
        let mut circuit = event_active_circuit();

        // Settle one timepoint first, so the capture is taken mid-run rather
        // than from a virgin world: values are resolved, drivers are indexed,
        // and the scheduler's tick and sequence counter have both moved.
        settle_at(&mut circuit, 1.0e-9);

        let expected = event_world_image(&circuit);
        let captured = circuit.transient_trial_state_snapshot();
        let at_capture = event_world_addresses(&circuit);

        // The rejected attempt: a later timepoint that drains what the first
        // one queued, schedules and supersedes more, and rewrites the resolved
        // node values.
        settle_at(&mut circuit, 3.0e-9);
        circuit.scheduler.xspice_event_queue.make_mut().schedule(
            9.0e-9,
            2,
            "out",
            "Aprobe",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );

        assert_ne!(
            event_world_addresses(&circuit),
            at_capture,
            "the attempt must have copied away from the captured world, or \
             the snapshot is observing it and this test proves nothing"
        );
        assert_ne!(
            event_world_image(&circuit).1,
            expected.1,
            "and it must have moved the scheduler, not merely touched it"
        );

        circuit.restore_nonlinear_state(captured);

        assert_eq!(
            event_world_addresses(&circuit),
            at_capture,
            "a rejected step must come back to the allocations the capture took"
        );
        let restored = event_world_image(&circuit);
        assert_eq!(
            restored.0, expected.0,
            "every resolved value, driver entry and event time must read as it \
             did before the attempt"
        );
        assert_eq!(
            restored.1, expected.1,
            "and the scheduler must be the captured scheduler in every kernel \
             field: pending events, slot, sequence counter, open tick and \
             supersede index"
        );
    }

    #[test]
    fn repeated_event_reject_cycles_including_a_backwards_bound_do_not_drift() {
        let mut circuit = event_active_circuit();
        settle_at(&mut circuit, 1.0e-9);

        // A reused snapshot buffer, refreshed per attempt, which is what the
        // transient loop actually holds.
        let mut attempt = circuit.transient_trial_state_snapshot();

        // Bounds that step forward and then back, the way a rejected step
        // retries at a smaller timepoint. A backwards bound opens a fresh due
        // slot (D5 clause 4), so it moves scheduler state a forward one does
        // not.
        for (round, time) in [4.0e-9, 8.0e-9, 6.0e-9, 2.0e-9, 7.0e-9]
            .into_iter()
            .enumerate()
        {
            circuit.refresh_transient_trial_state_snapshot(&mut attempt);
            let expected = event_world_image(&circuit);
            let at_capture = event_world_addresses(&circuit);

            settle_at(&mut circuit, time);
            circuit.scheduler.xspice_event_queue.make_mut().schedule(
                time + 5.0e-9,
                1,
                "out",
                "Aprobe",
                0,
                EventValue::Digital(DigitalValue::zero()),
            );

            circuit.restore_nonlinear_state(attempt);
            assert_eq!(
                event_world_addresses(&circuit),
                at_capture,
                "round {round}: repeated attempt/reject cycles must keep \
                 landing on the captured allocations, with no drift"
            );
            let restored = event_world_image(&circuit);
            assert_eq!(restored.0, expected.0, "round {round}: resolved values");
            assert_eq!(restored.1, expected.1, "round {round}: scheduler image");

            attempt = circuit.transient_trial_state_snapshot();
        }
    }

    #[test]
    fn a_quiet_step_leaves_the_event_world_shared_with_its_snapshot() {
        let mut circuit = mixed_event_and_time_driven_circuit();

        // Hold a capture across the step, so a write would have to copy away
        // from it. Without a live snapshot the world is unshared and every
        // write lands in place, which would prove nothing.
        let captured = circuit.transient_trial_state_snapshot();
        let at_capture = event_world_addresses(&circuit);

        let mut matrix =
            StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).expect("1x1 matrix should construct");
        let mut rhs = vec![0.0];
        circuit
            .stamp_xspice_transient_trial(&mut matrix, &mut rhs, 1.0e-9, 1.0e-9, &[0.0, 0.0, 0.0])
            .expect("finite code-model outputs stamp");
        circuit
            .accept_xspice_transient_timestep_with_coefficients(
                2.0e-9,
                1.0e-9,
                &[0.0, 0.0, 0.0],
                XspiceCompanionPolicy {
                    coefficients:
                        &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
            )
            .unwrap();

        // The pass genuinely ran: the time-driven model evaluated and queued a
        // breakpoint request. Without that, an untouched world would prove
        // only that nothing happened at all.
        assert_eq!(
            circuit.take_xspice_requested_breakpoints().len(),
            1,
            "the settle pass must actually have evaluated the instances"
        );
        assert_eq!(
            event_world_addresses(&circuit),
            at_capture,
            "a step whose gates emit nothing and whose queue holds nothing due \
             must copy neither the value maps nor the scheduler: the drain's \
             emptiness check and the scheduling sweep's pending-output check \
             are what keep it off the copy-on-write path"
        );

        drop(captured);
    }

    #[test]
    fn a_pending_but_not_yet_due_event_does_not_copy_the_event_world() {
        // A queue that is *not* empty, holding one event dated past the
        // timepoint being settled. The drain's guard is
        // `has_event_at_or_before`, not `is_empty`: a design whose next gate
        // output is still several analog steps away must not pay a copy at
        // every step in between.
        let mut circuit = mixed_event_and_time_driven_circuit();
        circuit.scheduler.xspice_event_queue.make_mut().schedule(
            5.0e-7,
            2,
            "out",
            "Ag0",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        assert!(!circuit.scheduler.xspice_event_queue.is_empty());

        let captured = circuit.transient_trial_state_snapshot();
        let at_capture = event_world_addresses(&circuit);

        settle_at(&mut circuit, 1.0e-9);

        assert_eq!(
            event_world_addresses(&circuit),
            at_capture,
            "an event dated beyond the settle bound is not due, so nothing may \
             be drained and nothing may be copied"
        );
        assert_eq!(
            circuit.scheduler.xspice_event_queue.len(),
            1,
            "and it must still be pending for the step that reaches its time"
        );

        drop(captured);
    }

    /// A runtime `cross` that fired nothing in a landed interval leaves the
    /// root that interval was cut for unresolved, and a generated compact
    /// model in the same circuit, which holds no analog event, does not
    /// answer for it.
    #[cfg(all(feature = "veriloga", feature = "veriloga-model-r2-cmc"))]
    #[test]
    fn a_runtime_cross_beside_a_generated_model_reports_its_unresolved_root() {
        let path =
            std::env::temp_dir().join(format!("rspice_landing_root_{}.va", std::process::id()));
        std::fs::write(
            &path,
            "`include \"disciplines.vams\"\n\
             module edge_count(p, n);\n\
               inout p, n;\n\
               electrical p, n;\n\
               real k;\n\
               analog begin\n\
                 @(cross(V(p, n) - 0.5, 1)) k = k + 1.0;\n\
                 I(p, n) <+ 1.0e-6 * k;\n\
               end\n\
             endmodule\n",
        )
        .expect("write module");
        let deck = format!(
            "* a runtime cross beside a generated R2\n\
             v1 a 0 1\n\
             x1 a 0 edge_count\n\
             r1 a b rmod r=1k\n\
             r2 b 0 1k\n\
             .model rmod r2_cmc\n\
             .hdl \"{}\"\n\
             .end\n",
            path.display().to_string().replace('\\', "/")
        );
        let netlist = crate::Netlist::parse(&deck).expect("deck parses");
        let engine = crate::engine::Engine::default().resolved_for_netlist(&netlist);
        let built = engine.build_circuit(&netlist);
        let _ = std::fs::remove_file(&path);
        let circuit = built.expect("circuit builds");
        assert!(circuit.has_generated_veriloga_devices());
        assert_eq!(circuit.veriloga_analog_devices().count(), 1);
        assert!(
            circuit.veriloga_landing_left_root_unresolved(0.0),
            "no cross fired after the landing's start, so its root is unresolved"
        );
    }
}
