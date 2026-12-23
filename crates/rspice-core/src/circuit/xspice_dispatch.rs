//! Net-to-instance sensitivity for the XSPICE settle loop.
//!
//! The settle loop used to open every delta cycle with a full pass: for each
//! registered instance, refresh its inputs, evaluate it, and drain whatever it
//! scheduled. On a gate-level design that is the wrong shape — a 288-gate
//! adder evaluated 288 instances per delta even when one input toggled — and
//! it is unnecessary, because the event kernel already knows which drivers
//! fired. This module is the inverse of that knowledge: given the nets an
//! executed event touched, which instances can possibly care.
//!
//! # What the map holds
//!
//! One entry per net that some instance reads events from, listing the
//! *registration indices* of those instances in ascending order — and one such
//! index per event-value family, because a digital drain and a real drain
//! report separate touched-node lists and the same net number can appear in
//! both. Registration
//! order is the order the settle loop walks, so a dispatch built from this map
//! visits instances in exactly the order a full pass would; the subset changes,
//! the sequence does not. That is what keeps a settled fixpoint bit-identical
//! rather than merely equivalent.
//!
//! The map is derived from port directions and connections alone, which are
//! fixed once the circuit is built, so it is cached and rebuilt only when the
//! instance list or the node numbering changes.
//!
//! # Why skipping an instance is sound
//!
//! Skipping is not justified by reasoning about what a model computes. It is
//! justified by showing that the skip is a *subset* of a skip the engine
//! already performs, and has been performing since before this module existed.
//!
//! [`XspiceInstance::evaluate`] already declines to run the model body when the
//! *event-input signature* — the value and accepted event time of every
//! event-driven input port — equals the signature recorded at the previous
//! evaluation, for models that declare
//! [`CodeModel::can_skip_unchanged_event_inputs`] **and only in transient**. So
//! the question is not "is this model a pure function of its inputs and state"
//! — the engine has already taken that position — but "can the caller predict
//! that the signature check will match, without paying for the check".
//!
//! The transient qualifier is part of the subset relation, not a detail: in DC
//! and AC that early return does not exist, the model body runs on every call,
//! and a flag a transient pass left clear says nothing about whether skipping
//! is safe. The dispatch is therefore disabled outside transient and the pass
//! runs whole, which is what it always did.
//!
//! It can, because of where the signature's ingredients come from.
//!
//! **Lemma.** Let `I` be an instance whose model opts in, and suppose no event
//! has touched any net in `I`'s input fan-in since `I` was last evaluated. Then
//! `refresh_event_input_signature` would produce exactly the recorded
//! signature.
//!
//! *Proof.* Every signature entry is read out of the instance context slots
//! written by `update_inputs_with_analog_transitions`, and for an event
//! connection those writes are copies of `digital_values[node]`,
//! `digital_event_times[node]`, `real_values[node]`, or `real_event_times[node]`
//! for a node the port is wired to. Those four maps are mutated in exactly one
//! place, `apply_xspice_events_at_or_before`, which writes only entries for the
//! nodes it reports as touched. Untouched nets therefore carry unchanged map
//! entries, hence unchanged context slots, hence an equal signature. ∎
//!
//! **Theorem.** Under the Lemma's hypothesis, omitting `I` from a pass is
//! observationally identical to including it. Including it would have:
//!
//! 1. set the transient companion coefficients and the one-step order flag on
//!    the instance context — slots read only by analog-output models, which
//!    [`XspiceInstance::supports_event_dirty_dispatch`] excludes;
//! 2. run `update_inputs_with_analog_transitions`, which rewrites the same
//!    values it wrote last time (Lemma) together with the per-port event load,
//!    itself a topology constant;
//! 3. run `evaluate`, which by the Lemma takes the early return and executes no
//!    model code;
//! 4. collected `analog_output_transitions`, empty because the eligibility rule
//!    admits no analog, differential, current-output, or hybrid connection;
//! 5. run `schedule_events`, which drains a pending queue that step 3 left
//!    empty;
//! 6. re-entered the event drain, which finds nothing new to apply.
//!
//! Step 3 also skips the context bookkeeping `evaluate` does before its early
//! return, and those omissions are inert for the same reason step 1 is. Clearing
//! the stamp buffer leaves the instance holding its previous stamps, which no
//! stamping walk can read: every one of them dispatches on connection kind, and
//! the eligibility rule admits none of the analog forms they match. Refreshing
//! the port-context bindings only assigns analog, differential, current-probe,
//! hybrid, and branch-current port nodes, which the same rule excludes. The
//! stale `time`, `timestep`, `analysis`, and phase are read only by model
//! bodies, which do not run, and the next real dispatch overwrites them first.
//! Condition 2 of the eligibility rule is doing that work, not condition 1.
//!
//! None of it is observable, so the fixpoint the loop settles to is
//! unchanged. ∎
//!
//! The hypothesis is tracked by one bit per instance,
//! [`XspiceInstance::event_inputs_dirty`], which is set whenever an event
//! touches a net in the instance's fan-in and cleared only inside `evaluate`,
//! in the same two places that establish the recorded signature is current. It
//! starts set, because before the first evaluation there is no recorded
//! signature for the Lemma to be about.
//!
//! Because the bit lives beside the signature it mirrors, on the instance
//! itself, it is captured and restored by exactly the snapshots that capture
//! and restore the signature and the four value maps —
//! `CircuitData::nonlinear_state_snapshot` clones them together — so a rejected
//! Newton probe or a retried timestep cannot leave the bit disagreeing with the
//! state it describes.
//!
//! The eligibility rule is deliberately narrow: a model that does not opt in,
//! or an instance with any non-event connection, is evaluated every pass as
//! before. Sources, oscillators, bridges, file-driven stimulus, and every
//! analog and hybrid model stay in that set.

use super::{CircuitData, NodeId, XspiceInstanceSet, XspiceInstances};
use crate::xspice::EventInputKind;
use std::collections::HashMap;

/// Which instances read events from which nets.
#[derive(Debug, Clone, Default)]
pub(crate) struct XspiceEventDispatch {
    /// Net to the ascending registration indices of the instances whose input
    /// ports read a digital value from it.
    digital_fanout: HashMap<NodeId, Vec<u32>>,
    /// The same for real-valued event inputs. Kept apart from the digital
    /// index because the two drains report separate touched-node lists and a
    /// net number means nothing without its kind.
    real_fanout: HashMap<NodeId, Vec<u32>>,
    /// Node to the ascending registration indices of the instances whose
    /// input ports read a *voltage* from it.
    ///
    /// Read by one caller: the accepted step's voltage projection, which moves
    /// node rows of the solution after the models have run and needs to know
    /// which of them that invalidates. Kept beside the event fan-outs because
    /// it is the same index over the same instance list, built in the same
    /// walk; kept apart from them because a node number means nothing without
    /// the kind of value being read from it.
    #[cfg(feature = "veriloga")]
    analog_fanout: HashMap<NodeId, Vec<u32>>,
    /// The instances that may not be skipped while their input nets are quiet:
    /// each is evaluated on the opening pass of every settle call. The others
    /// are evaluated there only when an event dirtied their inputs, which is
    /// a write, so the opening pass finds them in the record of written
    /// instances ([`XspiceInstances`]) and never asks the rest.
    always_evaluated: XspiceInstanceSet,
    /// Ascending registration indices of the instances whose driven outputs
    /// can read as anything but zero
    /// ([`crate::xspice::XspiceInstance::drives_continuous_outputs`]): the
    /// only ones a Newton iterate's output record has to visit.
    continuous_output_instances: Vec<u32>,
    /// Ascending registration indices of the instances the XSPICE matrix
    /// stamp can read a term from
    /// ([`crate::xspice::XspiceInstance::has_analog_stamp_surface`]). On a
    /// gate-level design that is the handful of bridges among thousands of
    /// gates, and the stamp visits them in registration order as before.
    analog_stamp_instances: Vec<u32>,
    /// Ascending registration indices of the converters whose input
    /// thresholds a coupled trial has bound
    /// ([`crate::xspice::XspiceInstance::has_mixed_input_thresholds`]), which
    /// elaboration does before the first evaluation.
    #[cfg(feature = "veriloga")]
    threshold_instances: Vec<u32>,
    /// The digital and the real event nets some instance that drives an
    /// analog output reads, each ascending: where an event can step an
    /// analog input.
    #[cfg(feature = "veriloga")]
    analog_facing: [Vec<NodeId>; 2],
    /// Passes one event settle may take with outputs still changing; see
    /// [`Self::max_event_passes`].
    max_event_passes: u32,
}

impl XspiceEventDispatch {
    /// Build the map for a fixed instance list.
    pub(crate) fn build(instances: &XspiceInstances) -> Self {
        let mut digital_fanout: HashMap<NodeId, Vec<u32>> = HashMap::new();
        let mut real_fanout: HashMap<NodeId, Vec<u32>> = HashMap::new();
        #[cfg(feature = "veriloga")]
        let mut analog_fanout: HashMap<NodeId, Vec<u32>> = HashMap::new();
        let mut always_evaluated = XspiceInstanceSet::new(instances.len());
        let mut continuous_output_instances = Vec::new();
        let mut analog_stamp_instances = Vec::new();
        #[cfg(feature = "veriloga")]
        let mut threshold_instances = Vec::new();
        let mut event_outputs = 0usize;
        for (index, instance) in instances.iter().enumerate() {
            event_outputs += instance.event_output_count();
            if !instance.supports_event_dirty_dispatch() {
                always_evaluated.insert(index);
            }
            let index = index as u32;
            #[cfg(feature = "veriloga")]
            if instance.has_mixed_input_thresholds() {
                threshold_instances.push(index);
            }
            if instance.drives_continuous_outputs() {
                continuous_output_instances.push(index);
            }
            if instance.has_analog_stamp_surface() {
                analog_stamp_instances.push(index);
            }
            instance.for_each_event_input_net(|kind, node| {
                let fanout = match kind {
                    EventInputKind::Digital => &mut digital_fanout,
                    EventInputKind::Real => &mut real_fanout,
                };
                let entry = fanout.entry(node).or_default();
                // Instances are visited in ascending registration order, so
                // the list stays sorted and a net repeated across an
                // instance's ports is appended at most once.
                if entry.last() != Some(&index) {
                    entry.push(index);
                }
            });
            #[cfg(feature = "veriloga")]
            instance.for_each_analog_input_net(|node| {
                let entry = analog_fanout.entry(node).or_default();
                if entry.last() != Some(&index) {
                    entry.push(index);
                }
            });
        }
        #[cfg(feature = "veriloga")]
        let analog_facing = [&digital_fanout, &real_fanout].map(|fanout| {
            let mut nodes: Vec<NodeId> = fanout
                .iter()
                .filter(|(_, readers)| {
                    readers
                        .iter()
                        .any(|reader| continuous_output_instances.binary_search(reader).is_ok())
                })
                .map(|(&node, _)| node)
                .collect();
            nodes.sort_unstable();
            nodes
        });
        Self {
            digital_fanout,
            real_fanout,
            #[cfg(feature = "veriloga")]
            analog_fanout,
            always_evaluated,
            continuous_output_instances,
            analog_stamp_instances,
            #[cfg(feature = "veriloga")]
            threshold_instances,
            #[cfg(feature = "veriloga")]
            analog_facing,
            max_event_passes: u32::try_from(event_outputs)
                .map_or(u32::MAX, |outputs| outputs.saturating_add(1)),
        }
    }

    /// Passes one event settle may take with outputs still changing before
    /// it is refused: ngspice's `max_event_passes`, one more than the event
    /// outputs in the circuit (xspice/evt/evtinit.c `EVTinit_limits`). Each
    /// pass moves an event at least one output further, so a network without
    /// a loop settles within it; one that does not is going round.
    #[inline]
    pub(crate) fn max_event_passes(&self) -> u32 {
        self.max_event_passes
    }

    /// The instances whose driven outputs can read as anything but zero, in
    /// registration order.
    #[inline]
    pub(crate) fn continuous_output_instances(&self) -> &[u32] {
        &self.continuous_output_instances
    }

    /// The instances the XSPICE matrix stamp can read a term from, in
    /// registration order.
    #[inline]
    pub(crate) fn analog_stamp_instances(&self) -> &[u32] {
        &self.analog_stamp_instances
    }

    /// The converters whose input thresholds a coupled trial has bound, in
    /// registration order. `instances` is the list the dispatch was built
    /// from: debug builds check that none was bound after it was.
    #[cfg(feature = "veriloga")]
    pub(crate) fn threshold_instances(&self, instances: &XspiceInstances) -> &[u32] {
        debug_assert!(
            instances
                .iter()
                .enumerate()
                .filter(|(_, instance)| instance.has_mixed_input_thresholds())
                .map(|(index, _)| index as u32)
                .eq(self.threshold_instances.iter().copied()),
            "an input converter was bound after the code-model dispatch was built"
        );
        &self.threshold_instances
    }

    /// Whether an event on `node` reaches an instance that drives an analog
    /// output, read as a digital or a real net alike.
    pub(crate) fn event_reaches_analog_output(&self, node: NodeId) -> bool {
        [EventInputKind::Digital, EventInputKind::Real]
            .into_iter()
            .flat_map(|kind| self.fanout(kind, node))
            .any(|reader| {
                self.continuous_output_instances
                    .binary_search(reader)
                    .is_ok()
            })
    }

    #[inline]
    fn fanout(&self, kind: EventInputKind, node: NodeId) -> &[u32] {
        let fanout = match kind {
            EventInputKind::Digital => &self.digital_fanout,
            EventInputKind::Real => &self.real_fanout,
        };
        fanout.get(&node).map_or(&[], Vec::as_slice)
    }

    /// The instances the opening pass of a settle evaluates whether or not
    /// their inputs are quiet.
    #[inline]
    pub(crate) fn always_evaluated(&self) -> &XspiceInstanceSet {
        &self.always_evaluated
    }

    /// Whether the instance at `index` may be skipped while its inputs are
    /// quiet.
    #[inline]
    pub(crate) fn is_dirty_dispatched(&self, index: usize) -> bool {
        !self.always_evaluated.contains(index)
    }

    /// Mark every instance reading `kind` values from `nodes` as having dirty
    /// inputs.
    ///
    /// This is the flag that outlives the current settle call: a driver moved
    /// onto the net, so the recorded event-input signature of everything
    /// downstream can no longer be assumed current. It is set even when the
    /// net's resolved value did not change, because the accepted event time is
    /// part of that signature.
    pub(crate) fn mark_fanout_dirty(
        &self,
        instances: &mut XspiceInstances,
        kind: EventInputKind,
        nodes: &[NodeId],
    ) {
        for &node in nodes {
            for &index in self.fanout(kind, node) {
                let index = index as usize;
                // Setting a bit that is already set is not worth the copy an
                // instance still shared with a rollback snapshot would
                // otherwise pay for it.
                if !instances[index].event_inputs_dirty() {
                    instances[index].make_mut().mark_event_inputs_dirty();
                }
            }
        }
    }

    /// Record every instance reading a voltage from `nodes` as owed an
    /// evaluation in the pass `pending` describes.
    ///
    /// The event flags have no counterpart here on purpose: an event drain
    /// reports what it wrote, so the persistent dirty bit can be set from the
    /// same list, while a moved node row is not an event and does not enter
    /// any instance's event-input signature. Only the pass is owed.
    #[cfg(feature = "veriloga")]
    pub(crate) fn record_analog_fanout_pending(
        &self,
        pending: &mut XspiceInstanceSet,
        nodes: &[NodeId],
    ) {
        for &node in nodes {
            let fanout: &[u32] = self.analog_fanout.get(&node).map_or(&[], Vec::as_slice);
            for &index in fanout {
                pending.insert(index as usize);
            }
        }
    }

    /// Record every instance reading `kind` values from `nodes` as owed an
    /// evaluation in the pass `pending` describes.
    pub(crate) fn record_fanout_pending(
        &self,
        pending: &mut XspiceInstanceSet,
        kind: EventInputKind,
        nodes: &[NodeId],
    ) {
        for &node in nodes {
            for &index in self.fanout(kind, node) {
                pending.insert(index as usize);
            }
        }
    }
}

impl CircuitData {
    /// Whether an event dated `since` or later reached an instance that
    /// drives an analog output, on a net `counts` admits: whether the event
    /// activity there stepped an analog input. An event that repeats a net's
    /// value counts too, and so does a change to what such an instance's
    /// inout port reads of the net's other drivers, which on a segregated net
    /// moves while the net's own value holds.
    #[cfg(feature = "veriloga")]
    pub(crate) fn xspice_analog_input_event_since(
        &mut self,
        since: crate::Value,
        counts: impl Fn(NodeId) -> bool,
    ) -> bool {
        if self.xspice_instances.is_empty() {
            return false;
        }
        self.ensure_xspice_event_dispatch();
        let Some(dispatch) = self.scheduler.xspice_event_dispatch.as_ref() else {
            return false;
        };
        let values = &self.scheduler.xspice_event_values;
        let [digital, real] = &dispatch.analog_facing;
        let dated = |times: &crate::xspice::EventNodeMap<crate::Value>, node: &NodeId| {
            times.get(node).is_some_and(|time| *time >= since) && counts(*node)
        };
        digital
            .iter()
            .any(|node| dated(&values.digital_event_times, node))
            || real
                .iter()
                .any(|node| dated(&values.real_event_times, node))
            || dispatch.continuous_output_instances.iter().any(|&index| {
                self.xspice_instances[index as usize]
                    .other_digital_drivers_dated_since(since, &counts)
            })
    }

    /// Discard the cached sensitivity map.
    ///
    /// Called wherever the instance list grows or the node numbering moves,
    /// which are the only two things the map depends on.
    pub(crate) fn invalidate_xspice_event_dispatch(&mut self) {
        self.scheduler.xspice_event_dispatch = None;
    }

    /// Whether the next code-model activation is a landing only
    /// ([`crate::numerics::integration::BreakpointManager::replace_landings`]):
    /// no net an event at that instant writes reaches an instance that drives
    /// an analog output, and none a mixed module shares is read by anything
    /// the analog side can see (`MixedDigitalCoordinator::net_restarts`).
    /// Evaluating the readers there changes no analog equation, so there is
    /// nothing to restart; the step after it is the one the controller
    /// proposes, as ngspice runs an event that reaches no analog breakpoint
    /// between its timepoints.
    ///
    /// Every event at the instant answers, not only the first: two clocks
    /// edging together, one into a process and one into a D/A bridge, step
    /// an analog input there whichever the queue holds first. A net a module
    /// shares wakes its processes, which may step a drive the analog side
    /// reads at that instant, so its events restart when the analog side can
    /// see that module. A coupled queue's events are still exact landings
    /// (`ActivationLanes::landing`); this only says which of them restart.
    pub(crate) fn next_xspice_activation_is_landing(&mut self) -> bool {
        if self
            .scheduler
            .xspice_event_queue
            .next_event_time()
            .is_none()
        {
            return false;
        }
        self.ensure_xspice_event_dispatch();
        let Some(dispatch) = self.scheduler.xspice_event_dispatch.as_ref() else {
            return false;
        };
        #[cfg(feature = "veriloga")]
        let shared = |node: usize| {
            self.scheduler
                .mixed_xspice_bindings
                .as_deref()
                .is_some_and(|bindings| {
                    bindings.contains_node(node) || bindings.contains_real_node(node)
                })
                && self
                    .scheduler
                    .mixed_digital_coordinator
                    .as_ref()
                    .is_none_or(|coordinator| coordinator.net_restarts(node))
        };
        #[cfg(not(feature = "veriloga"))]
        let shared = |_: usize| false;
        self.scheduler
            .xspice_event_queue
            .next_event_nodes()
            .all(|node| !shared(node) && !dispatch.event_reaches_analog_output(node))
    }

    /// Build the sensitivity map if it is not cached, so that later code can
    /// hold it by shared reference alongside mutable borrows of sibling
    /// fields.
    pub(crate) fn ensure_xspice_event_dispatch(&mut self) {
        if self.scheduler.xspice_event_dispatch.is_none() {
            self.scheduler.xspice_event_dispatch =
                Some(XspiceEventDispatch::build(&self.xspice_instances));
        }
    }
}
