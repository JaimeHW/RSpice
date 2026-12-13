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

/// The coordinator's run-ahead state.
#[derive(Clone, Default)]
pub(super) struct Lookahead {
    /// What the analog side reads, gathered from the instances when a
    /// transient first asks. `None` until then, and in every analysis that
    /// never asks: there each activation is a landing, as it always was.
    reads: Option<Arc<[AnalogRead]>>,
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
    #[doc(hidden)]
    pub fn run_ahead(
        &mut self,
        hosts: &[MixedSignalHost],
        horizon: f64,
    ) -> Result<(), MixedSignalError> {
        if !self.enabled || self.trial_open || self.accepted_time.is_none() {
            return Ok(());
        }
        if self.lookahead.reads.is_none() {
            self.lookahead.reads = Some(analog_reads(hosts, &self.maps, &self.real_event_nodes));
        }
        let tick = hdl_tick(horizon.max(0.0), |at| at.floor_tick(self.resolution))?;
        self.lookahead.horizon = tick;
        self.extend_ahead(tick)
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

#[cfg(test)]
mod tests {
    use super::RESTART_AHEAD_EVERY_POINT;

    /// A 1 MHz counter whose bit `bit` drives an RC, with a second process
    /// that reads the RC's node each microsecond and a converter on the bit.
    fn run(bit: u32, restart: bool) -> crate::engine::TransientResult {
        const SOURCE: &str = "`include \"disciplines.vams\"\n\
                              `timescale 1ns/1ps\n\
                              module cnt(f, q);\n\
                              \x20 input f; output q; electrical f;\n\
                              \x20 reg clk; reg [15:0] cnt; integer seen;\n\
                              \x20 parameter integer BIT = 0;\n\
                              \x20 assign q = cnt[BIT];\n\
                              \x20 initial begin clk = 0; cnt = 0; seen = 0; end\n\
                              \x20 always #500 clk = ~clk;\n\
                              \x20 always @(posedge clk) cnt <= cnt + 1;\n\
                              \x20 always #3000 if (V(f) > 0.4) seen = seen + 1;\n\
                              endmodule\n";
        let directory = std::env::temp_dir().join(format!(
            "rspice-run-ahead-{bit}-{restart}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("cnt.vams");
        std::fs::write(&path, SOURCE).unwrap();
        let deck = format!(
            "run ahead\n.hdl \"{}\"\n.param vcc=1.8\nxc f q cnt BIT={bit}\n\
             r1 q f 10k\nc1 f 0 1n\n.tran 1u 60u\n.end\n",
            path.display().to_string().replace('\\', "/")
        );
        let netlist = crate::Netlist::parse(&deck).unwrap();
        RESTART_AHEAD_EVERY_POINT.with(|flag| flag.set(restart));
        let result = crate::Engine::default().run_tran(&netlist, 60e-6, 1e-6);
        RESTART_AHEAD_EVERY_POINT.with(|flag| flag.set(false));
        let _ = std::fs::remove_dir_all(&directory);
        result.unwrap()
    }

    /// A run-ahead kept from one accepted point to the next answers what one
    /// started afresh at every point answers: the same points and the same
    /// values, to the bit. What the wheel reports depends on the committed
    /// store alone, which is what lets a resumed run take the uninterrupted
    /// run's steps.
    #[test]
    fn a_kept_run_ahead_answers_as_one_restarted_at_every_point() {
        for bit in [0, 3, 15] {
            let kept = run(bit, false);
            let restarted = run(bit, true);
            let bits = |values: &[f64]| {
                values
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                bits(&kept.time),
                bits(&restarted.time),
                "bit {bit}: the points"
            );
            for (column, (kept, restarted)) in
                kept.voltages.iter().zip(&restarted.voltages).enumerate()
            {
                assert_eq!(bits(kept), bits(restarted), "bit {bit}: column {column}");
            }
        }
    }
}
