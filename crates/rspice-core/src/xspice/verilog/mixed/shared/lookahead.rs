//! The digital kernel run ahead of the analog clock.
//!
//! # Which digital activations the analog stepper lands on
//!
//! An activation of the HDL wheel is owed an analog timepoint only when the
//! analog side can see what it does. The rule, applied where the stepper asks
//! for its next landing ([`MixedDigitalCoordinator::next_event_time`]) and
//! where a trial is opened ([`MixedDigitalCoordinator::open_trial`]):
//!
//! 1. From the committed store, the kernel runs its own queue ahead, one tick
//!    at a time and in tick order, on a copy that no analog value reaches:
//!    the A/D decisions stay as the accepted point left them, and the probe
//!    bank a process reads `V()` or `I()` through is emptied.
//! 2. The first tick whose settle changes something the analog side reads is
//!    the next landing: a D/A bridge's bit, a port bit or real a converter or
//!    code model reads, a discrete value an analog block reads, a digital
//!    edge an analog event control waits on, a `$finish`. So is a tick whose
//!    settle reads the analog solution at all — a probe read refuses on the
//!    empty bank, an analog-variable read asks for a sample the copy cannot
//!    give — and a tick whose settle the copy cannot finish for any other
//!    reason: the trial landed there finds out why, as it did before.
//! 3. Every earlier activation runs inside the analog step that contains it,
//!    in tick order, when the trial at the step's end drains the queue to its
//!    own tick. It adds no timepoint and no restart. Nothing it did is read
//!    by the analog side until the landing, and the analog side changes no
//!    input of the kernel without that step landing first: an A/D crossing
//!    inside the step is refined onto (`boundary_refinement_time`), an analog
//!    event (`cross`, `above`, `timer`, `absdelta`) and a coupled code
//!    model's event are landing targets of their own. A step that lands on
//!    such an input commits a store the run-ahead did not predict, and the
//!    run-ahead starts again from it.
//!
//! # Which landings restart the step
//!
//! A landing restarts the analog step — order and history reset, a tenth of
//! the interrupted step — only where the analog solution can be
//! discontinuous, which is where something analog steps. The analog side
//! sees an instance that meets an equation, samples the analog solution or
//! carries a converter (`MixedSignalHost::touches_analog`), and a code model
//! with an analog port. It sees, too, until nothing changes, every instance
//! or code model that writes a net something it sees reads: an event there
//! reaches the analog side through that chain, and a chain may take no time
//! at all. [`Reach`] is what it sees, found once from the instances' ports
//! and the code models' when a transient first asks; an instance's every
//! port counts as read, since a converter on an output converts the net it
//! stands on. The circuit asks it two questions:
//!
//! - whether the wheel's next activation restarts: only while some instance
//!   is seen, since an activation does not say whose processes it wakes;
//! - whether a code model's event on a net a module shares restarts: only
//!   if something seen reads that net.
//!
//! Every other such instant is a landing only
//! (`BreakpointManager::replace_landings`): the step is cut to land on it
//! exactly, so every event happens at the time and in the order it did,
//! and the step after it is the controller's. Ngspice and PSpice step a
//! digital event that reaches no analog node the same way. Before the
//! instances are read, at the operating point and the first step, every
//! activation restarts, as before.
//!
//! The run-ahead reaches only as far as the stepper can step from the
//! accepted point (`run_ahead`'s horizon), and a trial opened further extends
//! it first. What it reports is a function of the committed store and that
//! horizon alone, not of how many accepted points it has been kept across,
//! so a run resumed from a checkpoint asks the same question and gets the same
//! answer as the run it continues.
//!
//! # When the copy is still the committed store's future
//!
//! The copy is kept from one accepted point to the next while the committed
//! store is a prefix of it: the trial that was committed drained the queue
//! and took no write from outside the design
//! (`DigitalSignalStore::external_writes` did not move), and it stopped
//! short of the first tick the copy found visible. Anything else — an A/D
//! decision, a converter's or a code model's drive, a landing on the visible
//! tick, a restored checkpoint — starts it again from a fresh copy.

use super::*;
use std::collections::BTreeSet;

/// One thing the analog side reads of the shared store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum AnalogRead {
    /// One bit of a four-state signal: a D/A bridge's, or a port bit a
    /// converter or a code model reads.
    Bit(DigitalSignalId, u32),
    /// A whole signal: a discrete value an analog block reads, or a real port.
    Whole(DigitalSignalId),
}

/// What one [`AnalogRead`] saw.
#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Bit(Option<FourStateBit>),
    Value(Option<FourStateValue>),
    Real(Option<u64>),
}

fn see(host: &DigitalHost, read: AnalogRead) -> Seen {
    match read {
        AnalogRead::Bit(signal, bit) => Seen::Bit(host.read(signal).map(|value| value.bit(bit))),
        AnalogRead::Whole(signal) if host.is_real(signal) => {
            Seen::Real(host.read_real(signal).map(f64::to_bits))
        }
        AnalogRead::Whole(signal) => Seen::Value(host.read(signal).cloned()),
    }
}

/// An activation the wheel has due: its tick, and the process it belongs to.
pub(super) type Activation = (u64, Option<usize>);

/// The copy of the committed store run ahead, and what it found.
#[derive(Clone)]
pub(super) struct RunAhead {
    host: Box<DigitalHost>,
    /// The accepted time the copy was taken at, as bits.
    origin: u64,
    /// The committed store's [`DigitalHost::external_writes`] when the copy
    /// was taken.
    external_writes: u64,
    /// Every activation at or before this tick has run in `host`, and none of
    /// them was visible.
    reached: u64,
    /// The first visible tick, with the process whose activation it was, once
    /// found. `host` has run it, so nothing past it is known.
    visible: Option<Activation>,
}

/// A code model as [`Reach`] sees it.
pub(crate) struct CodeModelReach {
    /// The event nets it reads.
    pub(crate) reads: Vec<usize>,
    /// The event nets it writes.
    pub(crate) writes: Vec<usize>,
    /// Whether it has an analog port, so the analog side sees it.
    pub(crate) analog: bool,
}

/// What the analog side can see of the instances and the nets events cross;
/// see the module's rule on restarts.
#[derive(Debug)]
pub(super) struct Reach {
    /// Whether some instance can move the analog solution at an instant one
    /// of its processes runs.
    any: bool,
    /// The event nets something the analog side sees reads.
    nets: BTreeSet<usize>,
}

impl Reach {
    /// Found from the ports: the instances and code models the analog side
    /// sees directly, then, until nothing changes, every one that writes a
    /// net something seen reads.
    fn new(hosts: &[MixedSignalHost], models: &[CodeModelReach]) -> Self {
        let mut parties: Vec<(Vec<usize>, Vec<usize>, bool)> = hosts
            .iter()
            .map(|host| {
                let ports = &host.event_ports;
                (
                    ports.iter().map(|port| port.node).collect(),
                    ports
                        .iter()
                        .filter(|port| port.direction != DigitalLinkDirection::Input)
                        .map(|port| port.node)
                        .collect(),
                    host.touches_analog(),
                )
            })
            .collect();
        parties.extend(
            models
                .iter()
                .map(|model| (model.reads.clone(), model.writes.clone(), model.analog)),
        );
        let mut nets: BTreeSet<usize> = parties
            .iter()
            .filter(|(.., seen)| *seen)
            .flat_map(|(reads, ..)| reads.iter().copied())
            .collect();
        let mut grew = true;
        while grew {
            grew = false;
            for (reads, writes, seen) in &mut parties {
                if !*seen && writes.iter().any(|net| nets.contains(net)) {
                    *seen = true;
                    grew = true;
                    nets.extend(reads.iter().copied());
                }
            }
        }
        Self {
            any: parties[..hosts.len()].iter().any(|(.., seen)| *seen),
            nets,
        }
    }
}

/// The coordinator's run-ahead state.
#[derive(Clone, Default)]
pub(super) struct Lookahead {
    /// What the analog side reads, gathered from the instances when a
    /// transient first asks. `None` until then, and in every analysis that
    /// never asks: there each activation is a landing, as it always was.
    reads: Option<Arc<[AnalogRead]>>,
    /// What the analog side can see, found with `reads`.
    reach: Option<Arc<Reach>>,
    /// The tick the stepper can reach from the accepted point, as it last
    /// said.
    horizon: u64,
    ahead: Option<RunAhead>,
}

impl Lookahead {
    /// Forget the copy: the committed store moved in a way it did not predict.
    pub(super) fn forget(&mut self) {
        self.ahead = None;
    }

    fn is_active(&self) -> bool {
        self.reads.is_some()
    }
}

/// Whether a copy run ahead from one accepted point may answer at a later one.
/// Tests turn it off, to compare the kept copy with one taken afresh at every
/// accepted point.
fn keeps_ahead() -> bool {
    #[cfg(test)]
    {
        !RESTART_AHEAD_EVERY_POINT.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static RESTART_AHEAD_EVERY_POINT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The participant the copy runs beside: it has no analog solution and no
/// code model to hand anything to, so a settle that needs either is visible.
struct AheadParticipant;

impl DigitalActiveParticipant for AheadParticipant {
    /// Nothing outside the copy can break a cycle in it: a settle that would
    /// hand anything to a participant stops there. So a zero-delay loop is
    /// found by its repetition, as a trial beside no code model finds it.
    fn holds_hidden_step_state(&self) -> bool {
        false
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        if exchange.has_external_changes() {
            return Err(DigitalRunError::ExternalExecution {
                detail: "an event participant reads what this settle changed".into(),
            });
        }
        Ok(false)
    }
}

/// Every [`AnalogRead`] of the enrolled instances, in the shared store's ids.
fn analog_reads(
    hosts: &[MixedSignalHost],
    maps: &[DigitalLinkedInstance],
    real_event_nodes: &[(usize, DigitalSignalId)],
) -> Arc<[AnalogRead]> {
    let mut reads = Vec::new();
    for (host, map) in hosts.iter().zip(maps) {
        let global = |local: DigitalSignalId| map.signals.get(usize::from(local)).copied();
        for bridge in &host.state.bridges.dac {
            if let Some(signal) = global(bridge.signal) {
                reads.push(AnalogRead::Bit(signal, bridge.bit));
            }
        }
        for input in &host.discrete_inputs {
            if let Some(signal) = global(input.signal) {
                reads.push(AnalogRead::Whole(signal));
            }
        }
        for port in &host.event_ports {
            if port.direction == DigitalLinkDirection::Input {
                continue;
            }
            if let Some(signal) = global(port.signal) {
                reads.push(match port.bit {
                    Some(bit) => AnalogRead::Bit(signal, bit),
                    None => AnalogRead::Whole(signal),
                });
            }
        }
    }
    reads.extend(
        real_event_nodes
            .iter()
            .map(|(_, signal)| AnalogRead::Whole(*signal)),
    );
    reads.sort_unstable();
    reads.dedup();
    reads.into()
}

/// Run `host`'s activation at `tick` and say whether the analog side can see
/// what it did; see the module's rule.
fn settle_is_visible(host: &mut DigitalHost, reads: &[AnalogRead], tick: u64) -> bool {
    let before: Vec<Seen> = reads.iter().map(|read| see(host, *read)).collect();
    if host.analog_edges().is_raised() {
        host.analog_edges_mut().clear();
    }
    let finished = host.hdl_finish().is_some();
    if host.advance_to_with(tick, &mut AheadParticipant).is_err() {
        return true;
    }
    host.analog_edges().is_raised()
        || host.has_external_changes()
        || (!finished && host.hdl_finish().is_some())
        || reads
            .iter()
            .zip(&before)
            .any(|(read, seen)| see(host, *read) != *seen)
}

impl MixedDigitalCoordinator {
    /// Run the wheel ahead of the accepted point to `horizon` seconds, the
    /// furthest the stepper can step from it, and from then on land the
    /// analog side only on activations it can see; see the module's rule.
    ///
    /// A no-op before the first accepted point: the operating point and the
    /// first step of a transient land on every activation, as before.
    ///
    /// `code_models` lists the circuit's code models, asked once, with the
    /// instances, for the module's rule on restarts.
    pub(crate) fn run_ahead(
        &mut self,
        hosts: &[MixedSignalHost],
        horizon: f64,
        code_models: &dyn Fn() -> Vec<CodeModelReach>,
    ) -> Result<(), MixedSignalError> {
        if !self.enabled || self.trial_open || self.accepted_time.is_none() {
            return Ok(());
        }
        if self.lookahead.reads.is_none() {
            self.lookahead.reads = Some(analog_reads(hosts, &self.maps, &self.real_event_nodes));
            // Instances lent out leave the reach unknown, and every
            // activation restarting.
            if hosts.len() == self.maps.len() {
                self.lookahead.reach = Some(Arc::new(Reach::new(hosts, &code_models())));
            }
        }
        let tick = hdl_tick(horizon.max(0.0), |at| at.floor_tick(self.resolution))?;
        self.lookahead.horizon = tick;
        self.extend_ahead(tick)
    }

    /// Whether the wheel's next activation restarts the analog step that
    /// lands on it: while some instance the analog side sees could be among
    /// those it wakes, and before the instances have been read. See the
    /// module's rule on restarts.
    pub(crate) fn activation_restarts(&self) -> bool {
        self.lookahead.reach.as_ref().is_none_or(|reach| reach.any)
    }

    /// Whether a code model's event on the shared net `node` restarts the
    /// analog step that lands on it: if something the analog side sees reads
    /// the net, and before the instances have been read.
    pub(crate) fn net_restarts(&self, node: usize) -> bool {
        self.lookahead
            .reach
            .as_ref()
            .is_none_or(|reach| reach.nets.contains(&node))
    }

    /// The tick the committed store has run every activation through.
    fn committed_tick(&self) -> Result<u64, MixedSignalError> {
        Ok(hdl_tick(self.accepted_time.unwrap_or(0.0), |at| {
            at.floor_tick(self.resolution)
        })?)
    }

    /// Whether the kept copy is still the committed store's future.
    fn ahead_is_current(&self, ahead: &RunAhead, committed: u64) -> bool {
        (keeps_ahead() || Some(ahead.origin) == self.accepted_time.map(f64::to_bits))
            && ahead.external_writes == self.digital.external_writes()
            && committed <= ahead.reached
            && ahead.visible.is_none_or(|(tick, _)| tick > committed)
    }

    /// Whether the wheel is running ahead: a transient asked it to, and has
    /// accepted a point to run ahead from.
    pub(super) fn runs_ahead(&self) -> bool {
        self.lookahead.is_active() && self.accepted_time.is_some()
    }

    /// Make the run-ahead current and carry it to `tick`, or to its first
    /// visible tick if that comes first.
    pub(super) fn extend_ahead(&mut self, tick: u64) -> Result<(), MixedSignalError> {
        if !self.runs_ahead() {
            return Ok(());
        }
        let Some(reads) = self.lookahead.reads.clone() else {
            return Ok(());
        };
        let committed = self.committed_tick()?;
        let current = self
            .lookahead
            .ahead
            .as_ref()
            .is_some_and(|ahead| self.ahead_is_current(ahead, committed));
        if !current {
            let mut host = Box::new(self.digital.settled(DigitalHost::clone));
            host.sample_analog_probes(&vec![None; self.probes.len()]);
            host.discard_external_changes();
            self.lookahead.ahead = Some(RunAhead {
                host,
                origin: self.accepted_time.unwrap_or(0.0).to_bits(),
                external_writes: self.digital.external_writes(),
                reached: committed,
                visible: None,
            });
        }
        let ahead = self.lookahead.ahead.as_mut().expect("made current above");
        while ahead.visible.is_none() && ahead.reached < tick {
            let Some((next, process)) = ahead.host.next_tick_process() else {
                ahead.reached = tick;
                break;
            };
            if next > tick {
                ahead.reached = tick;
                break;
            }
            if settle_is_visible(&mut ahead.host, &reads, next) {
                ahead.visible = Some((next, process));
                break;
            }
            ahead.reached = ahead.reached.max(next);
        }
        Ok(())
    }

    /// The first activation the analog side must land on, at or before
    /// `limit`, with its process; `None` when the run-ahead is not running.
    ///
    /// `Some(None)` is an answer: nothing visible is due by `limit`.
    pub(super) fn visible_activation(
        &self,
        limit: u64,
    ) -> Result<Option<Option<Activation>>, MixedSignalError> {
        if !self.runs_ahead() {
            return Ok(None);
        }
        let committed = self.committed_tick()?;
        let Some(ahead) = self
            .lookahead
            .ahead
            .as_ref()
            .filter(|ahead| self.ahead_is_current(ahead, committed))
        else {
            return Ok(None);
        };
        // The visible tick is the first activation after `reached`, so one
        // past `limit` leaves nothing visible before it.
        match ahead.visible {
            Some(visible) if visible.0 <= limit => Ok(Some(Some(visible))),
            Some(_) => Ok(Some(None)),
            None => Ok((ahead.reached >= limit).then_some(None)),
        }
    }

    /// The horizon the stepper last gave [`Self::run_ahead`].
    pub(super) fn ahead_horizon(&self) -> u64 {
        self.lookahead.horizon
    }
}
