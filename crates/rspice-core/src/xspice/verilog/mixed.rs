//! Analog equations and electrical boundaries for a mixed Verilog-AMS module.
//!
//! A standalone host owns its digital runtime. Once enrolled in a circuit it
//! holds a signal view, and the circuit's shared runtime owns all HDL processes,
//! drivers and event queues. The analog solver evaluates transactional trials;
//! the circuit settles every participant before stamping or accepting a trial.
//!
//! Pure HDL port connections share resolved event bits in that runtime. Ports
//! attached to continuous devices retain their A/D or D/A electrical bridges;
//! a vector may have both kinds of bit connection.
//!
//! # The three time bases
//!
//! The analog side names a timepoint in seconds, chosen by a step controller
//! answering to local truncation error, and it lands wherever it lands. The
//! digital side counts ticks of a declared precision. A third kernel — XSPICE
//! — names its own event times in seconds again. Three different questions
//! cross between them, and they do not quantize the same way. Conflating them
//! is the mistake this section exists to prevent. **This is the one place all
//! three are stated; a call site states which of them it is using and why, and
//! never invents a fourth base.**
//!
//! All three are read off one exact time. The event kernel is keyed on an
//! [`Instant`](crate::xspice::event_scheduler::Instant) — the physical time
//! itself, quantized by nothing — so these three are the rules for reading an
//! instant *as a tick*, and none of them is a separate clock.
//!
//! *How far may the digital world be advanced?* is answered from the trial's
//! own timestamp, **floored** onto the tick grid — see
//! [`Instant::floor_tick`](crate::xspice::event_scheduler::Instant::floor_tick)
//! for why flooring rather than rounding. Rounding up here would run the
//! digital world past an analog instant the integrator has not accepted, which
//! is the one thing conservative lockstep forbids.
//!
//! *Which tick does an A/D transition's event land on?* is answered from that
//! transition's own interpolated crossing time, rounded to the **nearest**
//! tick, because Verilog-AMS LRM 2.4 section 7.3.6.1 places an analog event in
//! the digital domain at the nearest digital time tick.
//! [`MixedSignalHost::settle_analog_bridges`] clamps the answer forward
//! against the trial's tick, so this rounding can move a transition later but
//! never back into a slot the digital world has left.
//!
//! *Which tick does a wake from the other event kernel land on?* is answered
//! by **the dialect's own tool** —
//! [`Instant::foreign_event_tick`](crate::xspice::event_scheduler::Instant::foreign_event_tick).
//! By default it is the nearest tick: an XSPICE event reaches the HDL by the
//! rule section 7.3.6.1 gives an analog event, so whatever crosses into the
//! HDL at one instant reaches it at one tick, and a code model's 10.4 ns
//! output wakes a `1ns` module at 10 and its 10.6 ns output at 11. With the
//! ngspice dialect it is the tick at or before the event, which is where
//! ngspice-46's `d_cosim` writes an input into Icarus: the shim advances the
//! simulator by the whole ticks the event lies past it and then writes, so
//! 10.4 ns and 20.6 ns reach the module at 10 and 20. Either way the wake is
//! clamped forward against the ticks the trial has already run, so neither
//! rule moves an event back into a slot the digital world has left; and
//! HDL-to-XSPICE stays exact, an HDL tick `T` delivered at precisely the
//! instant `T` names, which is what `external_models.rs` stamps.
//!
//! The tick is read off the event's own key. In a coupled run a code model's
//! output within one coincidence window of a tick image is keyed at that
//! image, so either rule names that tick; the floor also reads an instant less
//! than one window before an image as that tick, where the plain floor would
//! run the wake a whole tick early. The window and its causality clamp are
//! stated once, as "one instant, one key" on
//! [`Instant`](crate::xspice::event_scheduler::Instant).
//!
//! A fourth question is not a fourth base. It asks which of the answers above
//! a particular crossing gets, and it is written here because the answer is
//! only correct when read beside them.
//!
//! *Which instant does a crossing the digital half caused get?* **The trial's
//! endpoint**, and its tick is that endpoint's floored tick — the first
//! question's answer rather than the second's. A step in which the discrete
//! half moved something the analog equations read — a D/A bridge's level, or
//! a discrete variable an analog block references — is a step whose continuous
//! problem changed inside it. A threshold an A/D input crosses on the re-solve
//! was carried across *by that movement*, at the instant the movement
//! happened; it is not a root the interval's own solution passed through,
//! because no single solution of this interval ever passed through it.
//! Interpolating it across the whole step dates it wherever two iterates
//! happen to differ, which can be *before* the edge that caused it — an effect
//! preceding its cause, and a `$abstime` no physics produced. So it is dated
//! where its cause is, and [`MixedSignalHost::boundary_refinement_time`]
//! asks the controller for no interior root on such a step. A crossing with no
//! such feedback before it in the same trial is the circuit's own: it keeps
//! the interpolated instant and the nearest-tick rule above, because dating it
//! at the endpoint would be a setup/hold-class error on a sampling edge. So
//! does one beside a drive the activity due at the trial's own timepoint
//! moved: that drive acts from the first instant after the timepoint, and the
//! step onto it is solved with the drive from before
//! ([`MixedSignalHost::digital_feedback_into_interval`]).
//!
//! "Before it" spans the Newton probes of one candidate rather than one trial.
//! The solver rolls a probe back before the solution that probe's write moved
//! is ever solved, so the fact is latched per candidate instead of re-read per
//! trial — `CandidateLedger` carries that argument. It is the same question
//! about the same movement, asked where the re-solve actually happens; nothing
//! is dated by where it fell relative to another crossing.
//!
//! "Exact" in the HDL-to-XSPICE direction is exact for an event the wheel
//! itself timed — the stepper lands on a scheduled tick bit-exactly, through a
//! breakpoint. An HDL edge that a *mid-step* A/D crossing caused reaches
//! XSPICE at the trial's endpoint instead, because the continuous half has a
//! solution only there and `XspiceDigitalParticipant::settle_active` refuses a
//! wave assembled at any other instant.
//!
//! Either way the unquantized analog time is kept for everything that is
//! answered in seconds: the trial's own bookkeeping, the interpolated instant
//! an A/D bridge crossed its threshold — which is also the `$abstime` every
//! process woken by that crossing reads — and the breakpoint
//! [`MixedSignalHost::next_event_time`] hands back. The one quantity that
//! stays at the trial's endpoint is the *analog candidate instant*, because
//! the continuous half has a solution only there; `DigitalHost`'s
//! `force_many_from_analog_at` is where the two are carried apart.
//!
//! Several analog timepoints therefore share one tick, which is what a declared
//! precision means, and the host's monotonicity is enforced on the *analog*
//! time rather than on the tick: a repeat of an accepted timepoint would
//! advance the integrator twice.
//!
//! The RSpice guarantee those two quantities together amount to: **in a
//! process woken by a boundary event — an A/D crossing, or a wake from the
//! other event kernel — `$abstime` is that event's own physical instant, and
//! it need not equal `$realtime` scaled by the time unit.** The tick answers
//! "where on the wheel am I", `$abstime` answers "when did the cause happen",
//! and at a sub-tick instant only one of them can be exact. They are reported
//! apart rather than one being rounded onto the other. What is guaranteed
//! across them is the ordering: within one trial the published tick never
//! decreases, and nothing a woken process schedules can come due at a physical
//! time before the instant that woke it.
//!
//! # Which node index is which
//!
//! Every node this module names — a module terminal, an A/D sense pair, a D/A
//! output pair — is a **circuit-node id**, with `0` meaning ground, exactly as
//! [`VerilogADevice`] takes its terminal mapping. The matrix row for a node is
//! `id - 1`, and ground has no row. Bridges used to be given raw matrix rows
//! instead, which made `0` mean ground on one side of the module and the
//! circuit's first node on the other; a bridge referred to ground then stamped
//! its Thevenin conductance onto whichever node happened to occupy row zero.

mod analog_drivers;
mod analog_events;
mod analog_samples;
#[doc(hidden)]
pub mod checkpoint;
pub(super) mod digital_edges;
mod drive_edges;
mod periodic;
mod shared;
mod standalone;
mod traced;
use analog_samples::{AnalogModelParticipant, PreparedAnalogStamp};
#[doc(hidden)]
pub use drive_edges::DriveEdgeReport;
#[cfg(test)]
pub(crate) use shared::COPY_EVERY_ENDPOINT;
pub(crate) use shared::CodeModelReach;
pub(crate) use shared::GeneratedHdlInstance;
use shared::MixedDigital;
#[cfg(test)]
pub(crate) use shared::RESTART_AHEAD_EVERY_POINT;
#[doc(hidden)]
pub use shared::checkpoint as coordinator_checkpoint;
#[doc(hidden)]
pub use shared::{CoordinatorEquilibriumImage, MixedDigitalCoordinator, SharedTrialCursor};
use standalone::StandaloneExecution;
#[doc(hidden)]
pub use traced::{HdlSignalSource, HdlVariable, SignalWriters};

use std::fmt;
use std::sync::Arc;

use rspice_veriloga::canonical_ir::VectorBounds;
use rspice_veriloga::canonical_ir::digital_eval::DigitalEvalError;
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;
use rspice_veriloga::canonical_ir::ids::{DigitalAnalogProbeId, DigitalSignalId};
use rspice_veriloga::device::{
    SolvedStep, VerilogADevice, VerilogADeviceCheckpoint, VerilogAEvaluationSnapshot,
};
use rspice_veriloga::four_state::FourStateBit;
use rspice_veriloga::vm::IntegrationCoefficients;
use rspice_veriloga::{CompilerOptions, VerilogACompiler};

use super::DigitalRunError;
use super::host::DigitalHost;
use crate::xspice::event_scheduler::{Instant, SchedulerError, SchedulerLimits, TimeResolution};
use crate::xspice::models::OFFICIAL_BRIDGE_TIMING_MIN;
use crate::xspice::settle_cost;
use crate::xspice::threshold_crossing::{
    crossing_below_resolution, endpoint_root_window, first_landing_after, root_landing,
    threshold_crossing_time,
};

/// Read an analog time as an HDL-visible tick, through the instant it is.
///
/// An analog time is an [`Instant`] before anything asks which tick it is on:
/// that is the kernel's key, and it is exact. This is the one direction that
/// quantizes, and *which* of the three rules applies is the caller's question
/// — advance floors, an A/D crossing takes the nearest, a wake from the other
/// event kernel takes its dialect's — so the caller names the rule and this
/// names the refusal. A time that is no instant at all (negative, infinite,
/// NaN) is refused here, with exactly the error the rounding rules report for
/// it.
fn hdl_tick(
    seconds: f64,
    rule: impl FnOnce(Instant) -> Result<u64, SchedulerError>,
) -> Result<u64, DigitalRunError> {
    let at = Instant::from_seconds(seconds)
        .ok_or(SchedulerError::SecondsNotRepresentable { seconds })?;
    rule(at).map_err(DigitalRunError::from)
}

/// Which half of a boundary a reported bit came from.
///
/// A deck node can carry both: one module drives it through a D/A bridge while
/// another samples it through an A/D bridge. The two bits are then answers to
/// different questions — what was put on the net, and what a particular reader
/// made of the voltage that resulted — and they disagree over the interval the
/// analog node spends crossing that reader's threshold. Anything that has to
/// publish *the* value of the net resolves that with this, and the driver wins:
/// the net's value is what its driver put there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)]
pub enum BoundaryBitSource {
    /// A D/A bridge: what the module drives onto the deck node.
    Driven,
    /// An A/D bridge: what the module read off the deck node.
    Sampled,
}

/// How many consecutive accepted timepoints may each move one boundary net
/// before the interleave calls it feedback rather than signal.
///
/// A boundary net a resolved waveform drives moves at most once in several
/// accepted timepoints. Both directions make that so, and neither is a
/// coincidence: a D/A output's next activation is a breakpoint the stepper
/// lands on exactly, and between two of them the LTE controller re-expands the
/// step; an A/D input's threshold crossing is interpolated inside one accepted
/// step, so resolving the crossing is what the controller is doing rather than
/// something it does repeatedly.
///
/// A net that moves at *every* accepted timepoint for this long is therefore
/// not a signal this stepper failed to resolve. It is a boundary the analog
/// solution flips and that flips the analog solution: the comparator whose
/// digital inverse drives its own reference, with no delay anywhere in the
/// loop. Such a loop has no consistent value at one timepoint, so there is
/// nothing for a smaller step to find, and the run would otherwise chatter to
/// `tstop` and report a trace.
///
/// # The one move this count does not take
///
/// A move the discrete half's *own* schedule explains is not evidence of that
/// loop, and is not counted: see [`BoundaryMove::Scheduled`]. The premise above
/// — a resolved waveform moves a boundary net once in several accepted points —
/// holds only while the stepper has points to spare between two activations. A
/// clock whose period is a few minimum steps does not leave it any: the step
/// after a landed activation restarts at a tenth of the gap to the next one
/// (`transient::breakpoint`), the floor clamps that back up, and the stepper
/// then lands on every tick and on nothing else. Such a clock moved its D/A
/// bridge at every accepted point and was refused here as a zero-delay loop —
/// a 10 fs `always #0.01` toggle under a millisecond maximum step at point 129,
/// with the analog side entirely passive. The schedule is the fact there, and
/// the bound that belongs to a schedule is the transient stepper's own
/// (`sub_minimum_activation_check`), which measures the rate the run advances
/// at rather than the boundary.
///
/// The exchange is deliberate: feedback through a module that *does* delay its
/// reaction — `always @(c) #1 y = ~c` — is now bounded by that schedule guard
/// rather than by this one, and this one keeps the loop it was written for, the
/// one with no delay anywhere in it.
///
/// 128 rather than a smaller number because the cost of being wrong is
/// asymmetric: a false positive refuses a deck that would have run, and a false
/// negative costs the extra timepoints it takes to reach the ceiling.
const MAX_CONSECUTIVE_BOUNDARY_FLIPS: u32 = 128;

/// How many of the boundary states a failed operating point's rejected solves
/// settled to are kept, most recent last, each one differing from the one
/// before it.
///
/// Enough to hold several turns of a loop through a handful of nets, which is
/// what a cycle is recognised by; the oldest are dropped first, because the
/// question asked of them is where the iteration *ended up*.
const OPERATING_POINT_STATE_HISTORY: usize = 64;

/// How many times the failed operating point's solves must have come back to
/// the boundary state they ended in, after leaving it, before the failure is
/// called a cycle: three, the repeated switching a failure on its own takes
/// as evidence elsewhere (a net named in a convergence failure's context),
/// so one excursion of a damped Newton step and back is never enough.
const MIN_OPERATING_POINT_REVISITS: usize = 3;

/// How many of a boundary net's most recent values a diagnostic carries.
///
/// Eight, because the evidence a reader needs from a chattering net is the
/// *pattern* — an alternation says feedback, a run of one value says the count
/// is measuring something else — and eight values show a period-two or
/// period-four alternation unambiguously. They are carried as two bits each in
/// a `u16` so an accepted timepoint costs a shift rather than an allocation.
const BOUNDARY_VALUE_HISTORY: u32 = 8;

/// What one recorded value did to a boundary net, as the flip run counts it.
///
/// The three cases are what separate the loop [`MAX_CONSECUTIVE_BOUNDARY_FLIPS`]
/// is about from a schedule that merely runs faster than the stepper can spare
/// points for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryMove {
    /// The net holds the value the previous record left it at. The run ends:
    /// an interval the solver resolved without the boundary moving is exactly
    /// what a loop never produces.
    Still,
    /// The net moved at a timepoint the discrete half had an activation of its
    /// own due at — the schedule's own tick, and the module's own doing.
    ///
    /// The run neither grows nor restarts. It does not grow because the move
    /// is explained: a process woke on its own delay and assigned the net, and
    /// no analog solution took part in deciding that it should. It does not
    /// restart either, because a scheduled activation is no evidence that a
    /// loop underneath it has stopped — a design with both keeps whatever run
    /// its unexplained moves have built, and is still refused at the ceiling.
    Scheduled,
    /// The net moved with nothing in the discrete half's queue to explain it,
    /// so the only thing that can have moved it is the analog solution at this
    /// timepoint. This is the move the ceiling counts.
    Unexplained,
}

/// One boundary net's retained values and consecutive movement count.
/// Accepted histories record every timepoint; diagnostic probe histories
/// record only changes and are stored separately from accepted state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BoundaryNetHistory {
    /// Consecutive recorded values that moved this net with nothing scheduled
    /// to explain the move.
    run: u32,
    /// The last [`BOUNDARY_VALUE_HISTORY`] recorded values, two bits each,
    /// most recent in the low bits.
    recent: u16,
    /// How many of those slots have been written, so a young net does not
    /// report seven zeroes it never held.
    filled: u32,
}

impl BoundaryNetHistory {
    fn code(bit: FourStateBit) -> u16 {
        match bit {
            FourStateBit::Zero => 0,
            FourStateBit::One => 1,
            FourStateBit::Unknown => 2,
            FourStateBit::HighImpedance => 3,
        }
    }

    fn spelling(code: u16) -> &'static str {
        match code {
            0 => "0",
            1 => "1",
            2 => "x",
            _ => "z",
        }
    }

    fn push(&mut self, bit: FourStateBit, move_kind: BoundaryMove) {
        self.recent = (self.recent << 2) | Self::code(bit);
        self.filled = self.filled.saturating_add(1).min(BOUNDARY_VALUE_HISTORY);
        self.run = match move_kind {
            BoundaryMove::Still => 0,
            BoundaryMove::Scheduled => self.run,
            BoundaryMove::Unexplained => self.run.saturating_add(1),
        };
    }

    /// The retained values, oldest first.
    fn values(&self) -> Vec<String> {
        (0..self.filled)
            .rev()
            .map(|slot| Self::spelling((self.recent >> (2 * slot)) & 0b11).to_string())
            .collect()
    }
}

/// One net of the joint boundary state an operating point's rejected solves
/// are recorded by, as an index into the table it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateNet {
    /// `bridges.adc`: the module's own A/D bridge.
    Adc(usize),
    /// `bridges.dac`: the module's own D/A bridge.
    Dac(usize),
    /// `event_ports`: a logic port on the shared event domain, converted by a
    /// deck converter or driven and read there directly by code models and
    /// other modules.
    Port(usize),
}

/// Every net of the joint boundary state, in record order, with the signal
/// and bit it is read from: the module's own A/D bridges that publish a bit,
/// its D/A bridges, then every logic event port, converted or not. A real
/// port is left out: its value is a sample of a continuous one, so it names
/// no discrete state to come back to.
fn operating_point_state_nets<'a>(
    bridges: &'a Bridges,
    ports: &'a [EventPort],
) -> impl Iterator<Item = (StateNet, DigitalSignalId, u32)> + 'a {
    let adc = bridges
        .adc
        .iter()
        .enumerate()
        .filter_map(|(index, bridge)| Some((StateNet::Adc(index), bridge.signal?, bridge.bit)));
    let dac = bridges
        .dac
        .iter()
        .enumerate()
        .map(|(index, bridge)| (StateNet::Dac(index), bridge.signal, bridge.bit));
    let ports = ports
        .iter()
        .enumerate()
        .filter_map(|(index, port)| Some((StateNet::Port(index), port.signal, port.bit?)));
    adc.chain(dac).chain(ports)
}

/// One net's value in a recorded joint state.
fn state_code(bit: FourStateBit) -> u8 {
    BoundaryNetHistory::code(bit) as u8
}

/// The turn of the cycle a sequence of joint boundary states ended in: where
/// its earliest retained visit to the last state is, and how many times the
/// sequence came back to that state after leaving it. Consecutive states
/// differ, so every earlier visit is a return. `None` unless there were at
/// least [`MIN_OPERATING_POINT_REVISITS`].
fn operating_point_cycle_span(
    states: &std::collections::VecDeque<Box<[u8]>>,
) -> Option<(usize, usize)> {
    let last = states.back()?;
    let mut first = None;
    let mut returns = 0;
    for (index, state) in states.iter().enumerate().take(states.len() - 1) {
        if state == last {
            first.get_or_insert(index);
            returns += 1;
        }
    }
    (returns >= MIN_OPERATING_POINT_REVISITS).then(|| (first.unwrap_or(0), returns))
}

/// One instance's accepted boundary histories, as an acceptance would leave
/// them: parallel to `bridges.adc`, `bridges.dac` and `event_ports`.
struct BoundaryHistories {
    adc: Vec<BoundaryNetHistory>,
    dac: Vec<BoundaryNetHistory>,
    ports: Vec<BoundaryNetHistory>,
}

/// What is remembered about one candidate timepoint across the Newton probes
/// the solver rolls back.
///
/// Two facts, one keying rule. Both belong to the *candidate* rather than to
/// any trial opened on it, and both would be erased by the rollback if they
/// lived inside one — so they live here, keyed by the candidate's own
/// timestamp, and are forgotten by [`Self::clear`] when a new accepted point
/// opens a new interval.
///
/// # The causal latch
///
/// [`ActiveTrial::digital_feedback`] answers the fourth question of this
/// module's "three time bases" — did the discrete half move something the
/// analog equations read inside this interval — by comparing the store against
/// the image taken when the trial opened. That comparison is exact, and it is
/// blind in exactly one place.
///
/// The engine's re-solve is not a later pass of one trial. It is the next
/// Newton probe: the circuit's trial protocol opens, settles, stamps and rolls
/// back a probe trial for every Newton evaluation, and then opens a fresh trial
/// from the accepted store to inspect the converged candidate. A write that
/// lands in probe *k* is undone before probe *k+1* opens and before the
/// inspection opens, while its effect — the analog solution it moved — is
/// precisely what those later evaluations solve. So at the moment the effect is
/// dated, the fact that caused it is true of the *candidate* and false of every
/// trial that can be asked about it, and no pass-local reading of the store can
/// recover it.
///
/// Arming records which bridges had *already* published when the write landed:
/// those crossed before it and are the circuit's own. Every other bridge found
/// crossing on this candidate first appears after the write and is dated where
/// its cause is.
///
/// What that approximates is what [`ActiveTrial::digital_feedback`] already
/// approximates and for the same reason: a crossing the circuit caused in the
/// same interval as such a movement cannot be separated from it, because
/// re-solving lands on the movement again. What it does *not* do is date a
/// crossing by where it fell relative to another one. Two crossings on a
/// candidate nothing fed back into keep their own instants however they are
/// ordered — which matters because interpolation is a chord, and a chord across
/// a curved rise can order two roots the other way round on a long interval
/// than on the short one that lands the later of them.
///
/// # The rejected-probe samples
///
/// Diagnostic-only transitions from completed, rejected solver probes, kept for
/// the same reason and keyed the same way. Changes are retained so a failed
/// damping attempt's repeated identical samples cannot erase earlier switching.
/// Acceptance and checkpoints exclude them.
///
/// # The located crossings
///
/// A converter root found inside a candidate's interval rolls that candidate
/// back and lands just past the crossing (`root_landing`). The crossing
/// is kept here across the rollback, and decides the landing when the landed
/// sample has crossed, so that the event is dated at the crossing rather
/// than at the landing; see [`crate::xspice::LocatedCrossing`]. A landing
/// that reads short of the threshold has not crossed, and holds.
///
/// # Who owns one
///
/// The circuit's scheduler, which parks one per enrolled instance between
/// trials and lends it to the instance for the life of a trial — see
/// [`MixedSignalHost::install_candidate_ledger`]. A standalone host keeps its
/// own and is never parked; that path retires with the per-host wheel.
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct CandidateLedger {
    /// The candidate timestamp the latch below was armed for. `None` when
    /// nothing is latched: a new accepted point opens a new interval and the
    /// write that was latched is now part of the accepted state rather than of
    /// a step.
    carried_time: Option<f64>,
    /// The A/D bridges that had already published in the trial that armed this.
    /// Parallel to `bridges.adc`.
    innocent: Vec<bool>,
    /// The candidate the rejected-probe samples below belong to.
    probe_time: Option<f64>,
    probes: usize,
    adc: Vec<BoundaryNetHistory>,
    dac: Vec<BoundaryNetHistory>,
    /// Parallel to `MixedSignalHost::event_ports`. A port whose electrical
    /// conversion is a shared converter is the module's side of that boundary,
    /// so a loop closed through the converter is observed here.
    ports: Vec<BoundaryNetHistory>,
    /// The crossing each converter root last located inside a candidate's
    /// interval. Parallel to `bridges.adc`, and grown on first use.
    located: Vec<Option<HeldCrossing>>,
    /// The whole boundary state each rejected solve of the operating point
    /// (the candidate at t = 0) settled to, oldest first: one two-bit code per
    /// net in [`operating_point_state_nets`] order, a new
    /// entry only when it differs from the last, at most
    /// [`OPERATING_POINT_STATE_HISTORY`]. The per-net histories above say how
    /// often each net moved; only the joint state says the iteration came
    /// back to where it had been.
    states: std::collections::VecDeque<Box<[u8]>>,
    /// The state being recorded, reused between solves.
    state_scratch: Vec<u8>,
}

impl CandidateLedger {
    #[doc(hidden)]
    pub fn has_pending_candidate(&self) -> bool {
        self.carried_time.is_some()
            || self.probe_time.is_some()
            || self.located.iter().any(Option::is_some)
    }

    /// Keep the crossing converter root `bridge` located on this candidate.
    fn locate(&mut self, bridge: usize, crossing: HeldCrossing) {
        if self.located.len() <= bridge {
            self.located.resize(bridge + 1, None);
        }
        self.located[bridge] = Some(crossing);
    }

    /// The crossing converter root `bridge` located, when candidate `time`
    /// lies between it and the root's landing.
    fn located_at(&self, bridge: usize, time: f64) -> Option<HeldCrossing> {
        self.located
            .get(bridge)
            .copied()
            .flatten()
            .filter(|crossing| crossing.time <= time && time <= crossing.landing)
    }

    /// Record whether the crossing converter root `bridge` located decided
    /// candidate `time`, for the converter it is handed to.
    fn mark_decided(&mut self, bridge: usize, time: Option<f64>) {
        if let Some(Some(crossing)) = self.located.get_mut(bridge) {
            crossing.decided_at = time;
        }
    }

    /// The crossing that decided converter root `bridge` at candidate `time`.
    fn decided(&self, bridge: usize, time: f64) -> Option<HeldCrossing> {
        self.located
            .get(bridge)
            .copied()
            .flatten()
            .filter(|crossing| crossing.decided_at == Some(time))
    }

    /// Whether a crossing found on candidate `time` was carried by the write
    /// this latched.
    fn carries(&self, time: f64, bridge: usize) -> bool {
        self.carried_time == Some(time) && !self.innocent.get(bridge).copied().unwrap_or(false)
    }

    /// Latch the fact that candidate `time` was fed back into, with the
    /// bridges that had already published recorded as innocent.
    ///
    /// Armed once per candidate — a later pass must not widen the innocent set
    /// with bridges that published *after* the write.
    fn arm(&mut self, time: f64, published: &[bool]) {
        if self.carried_time == Some(time) {
            return;
        }
        self.carried_time = Some(time);
        self.innocent.clear();
        self.innocent.extend_from_slice(published);
    }

    /// Forget this candidate.
    ///
    /// A new accepted point is a new interval: whatever the discrete half fed
    /// back into the candidate just accepted is now part of the accepted state
    /// that the next interval's crossings are interpolated from, so there is
    /// nothing left for it to have carried, and the probes that were rejected
    /// on the way there describe a timepoint the run has left behind. The
    /// vectors keep their allocations; only the keys are dropped.
    fn clear(&mut self) {
        self.carried_time = None;
        self.probe_time = None;
        self.located.clear();
        self.states.clear();
    }

    /// The candidate the causal latch is armed for, or `None`.
    ///
    /// Test-only: the production readers are [`Self::carries`] and
    /// [`Self::arm`], which ask about a named candidate rather than about
    /// whichever one is latched.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn carried_candidate(&self) -> Option<f64> {
        self.carried_time
    }

    /// [`Self::carries`], for the pin that asserts the keying rule.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn carries_at(&self, time: f64, bridge: usize) -> bool {
        self.carries(time, bridge)
    }
}

/// A crossing a converter root located inside a candidate's interval; see
/// [`CandidateLedger`]'s "located crossings".
#[derive(Debug, Clone, Copy)]
struct HeldCrossing {
    /// The interpolated crossing instant.
    time: f64,
    /// The decision on its far side.
    bit: FourStateBit,
    /// The threshold crossed.
    threshold: f64,
    /// Which way the input crossed it: `1.0` upward, `-1.0` downward.
    direction: f64,
    /// The latest candidate that is the root's landing: where
    /// [`MixedSignalHost::boundary_refinement_time`] puts it. For a crossing
    /// before the first instant the root may land on, the candidate that
    /// found it.
    landing: f64,
    /// The candidate this crossing last decided, if any.
    decided_at: Option<f64>,
}

impl HeldCrossing {
    /// Whether this crossing decides candidate `time`, whose sample is
    /// `sample`, in the interval from the accepted point `start` and its
    /// sample `start_sample`.
    ///
    /// It does when this sample lies past the threshold the way it was
    /// crossed, and the chord from the accepted sample through it meets the
    /// threshold within `window` of `time`. That is a sample taken on the
    /// crossing: on a 1 V/2 ns ramp a 6.8e-14 V rounding past is 1.4e-22 s
    /// along the chord, five decades inside a 2e-17 s floor. The event is
    /// then dated at the crossing rather than at the landing.
    ///
    /// A sample short of the threshold has not crossed, however near it reads
    /// and wherever the chord puts the crossing: an A/D crossing decides only
    /// at a landing strictly past the threshold, as a Verilog-AMS `cross()`
    /// event fires only past its root (VAMS-LRM 2.4 5.10.3.1). The candidate
    /// holds, and once accepted the next interval finds the crossing from it,
    /// one solver floor on where the chord puts it nearer than that. Decided
    /// short, the edge is published before the signal has crossed, and a
    /// later sample still short takes it back. On the crossing's own instant,
    /// which is the chord's, a 10 MHz sine chorded over 2.5 ns read 7e-5 V
    /// short, 0.95 ps before its root: the edge was published there, the next
    /// sample took it back, and the true crossing published it again, so one
    /// edge woke its processes twice.
    ///
    /// A sample further past is a curved signal that crossed before the chord
    /// said, and the root refines it from this sample as it always has:
    /// taking the chord's instant would date the event late by the chord's
    /// error (30 ps on a 1 MHz sine sampled every 10 ns).
    fn decides(self, time: f64, start: f64, start_sample: f64, sample: f64, window: f64) -> bool {
        if (sample - self.threshold) * self.direction <= 0.0 {
            return false;
        }
        let toward = self.threshold - start_sample;
        if toward == 0.0 {
            // The accepted sample sits on the threshold, so the crossing is
            // the accepted point itself: it decides every later candidate
            // whose sample has left the threshold the way it was crossed.
            return self.time <= start;
        }
        let progress = (sample - start_sample) * toward.signum();
        progress > 0.0 && (sample - self.threshold).abs() / progress * (time - start) <= window
    }

    fn located(self) -> crate::xspice::LocatedCrossing {
        use crate::xspice::DigitalState;
        crate::xspice::LocatedCrossing {
            time: self.time,
            state: match self.bit {
                FourStateBit::Zero => DigitalState::Zero,
                FourStateBit::One => DigitalState::One,
                _ => DigitalState::Unknown,
            },
            threshold: self.threshold,
        }
    }
}

/// One boundary net's part in a settle that would not quiet.
///
/// Crate-private, and rendered into the error rather than carried into it. The
/// structured form would be three public types — this, an enum for which
/// ceiling tripped, and a struct holding the list — and the only consumer any
/// of them would have is [`MixedSignalError`]'s own `Display`, which is not
/// worth three more public types. If a caller ever
/// needs to *branch* on a participant rather than read about one, that is the
/// point to publish them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundaryNetActivity {
    /// The module's own name for the net.
    signal: String,
    /// Circuit node the deck attached it to; `0` is ground. `None` for the
    /// input of a deck converter whose threshold this module watches: the
    /// name is the converter's own (`A1.in[0]`), and it has no node here.
    node: Option<usize>,
    /// Whether the module reads this net across an A/D bridge, or drives it
    /// across a D/A one.
    read_by_module: bool,
    /// The deck's name for the node, where it differs from the module's.
    deck: Option<String>,
    /// The deck converter the net crosses, `__rspice_auto_adc_0 (a2d)`;
    /// `None` for the module's own bridges, which have no instance.
    converter: Option<std::sync::Arc<str>>,
    /// For a net the module reads, every process a change of it wakes.
    wakes: Vec<String>,
    /// Who sets the net, where a diagnostic names it: for a net the module
    /// reads, the code models and other instances that drive its event net;
    /// for one it drives, the module's processes on the loop that write it.
    /// Empty where the diagnostic does not ask.
    drivers: Vec<String>,
    /// How many times the net moved: consecutive accepted timepoints for an
    /// accepted-flip run, settle passes within one trial for a pass limit, or
    /// transitions in the retained rejected-probe samples.
    moves: u32,
    /// The values it took, oldest first.
    recent: Vec<String>,
}

impl fmt::Display for BoundaryNetActivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = if self.read_by_module {
            "read by the module"
        } else {
            "driven by the module"
        };
        match self.node {
            Some(node) => write!(f, "net `{}` on circuit node {node}", self.signal)?,
            None => write!(f, "converter input `{}`", self.signal)?,
        }
        f.write_str(" (")?;
        if let Some(deck) = &self.deck {
            write!(f, "deck net `{deck}`; ")?;
        }
        f.write_str(side)?;
        if let Some(converter) = &self.converter {
            write!(f, " through converter {converter}")?;
        }
        if !self.drivers.is_empty() {
            let verb = if self.read_by_module {
                "driven by"
            } else {
                "written by"
            };
            write!(f, ", {verb} {}", self.drivers.join(", "))?;
        }
        if !self.wakes.is_empty() {
            write!(f, ", waking {}", self.wakes.join(", "))?;
        }
        write!(
            f,
            ") moved {} times and took {}",
            self.moves,
            self.recent.join(" ")
        )
    }
}

/// A failure at the mixed transient boundary.
#[derive(Debug, Clone, PartialEq)]
pub enum MixedSignalError {
    /// The caller cancelled work before the trial could commit.
    Aborted,
    /// A valid workload exceeded its configured resource budget.
    ResourceLimit(crate::resource::ResourceLimitError),
    /// Source compilation or analog runtime construction failed.
    Compile { detail: String },
    /// Digital execution failed.
    Digital(DigitalRunError),
    /// Analog evaluation or accepted-state handling failed.
    Analog { detail: String },
    /// The analog half evaluated to NaN or infinity at the trial point the
    /// solver handed it. Rejectable: the Newton loop cuts dt or steps the
    /// sources, exactly as it does for a plain analog Verilog-A instance.
    AnalogNonFinite { detail: String },
    /// The caller violated the begin/stamp/settle/accept-or-reject protocol.
    TrialProtocol { detail: String },
    /// An event boundary was skipped by the analog stepper.
    MissedDigitalBreakpoint {
        scheduled_seconds: f64,
        trial_seconds: f64,
    },
    /// A bridge declaration cannot be executed without guessing.
    InvalidBridge { detail: String },
    /// Cross-domain feedback did not quiet within the scheduler's delta cap.
    BridgeIterationLimit { tick: u64, limit: u32 },
    /// Cross-domain feedback the analog stepper cannot resolve, with the nets
    /// that were in it.
    ///
    /// A cross-domain zero-delay loop is unbounded in the same way a same-tick
    /// digital one is, and it is diagnosed the same way: the ceiling exists to
    /// turn an unbounded process into evidence, and the evidence is the
    /// participants.
    BoundaryOscillation {
        /// Digital tick of the timepoint that tripped the ceiling.
        tick: u64,
        /// The ceiling's value.
        limit: u32,
        /// Whether the ceiling counted settle passes inside one trial, rather
        /// than consecutive accepted timepoints.
        within_one_timepoint: bool,
        /// The boundary nets that moved, busiest first and then in wiring order
        /// so the report is reproducible, each already rendered with its
        /// circuit node, its direction and the values it took.
        nets: Vec<String>,
    },
}

impl fmt::Display for MixedSignalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aborted => f.write_str("mixed Verilog execution aborted"),
            Self::ResourceLimit(error) => fmt::Display::fmt(error, f),
            Self::Compile { detail } => write!(f, "mixed Verilog compilation failed: {detail}"),
            Self::Digital(error) => write!(f, "mixed Verilog digital execution failed: {error}"),
            Self::Analog { detail } => write!(f, "mixed Verilog analog execution failed: {detail}"),
            Self::AnalogNonFinite { detail } => write!(
                f,
                "mixed Verilog analog half produced a non-finite value at a trial iterate: {detail}"
            ),
            Self::TrialProtocol { detail } => {
                write!(f, "mixed Verilog trial protocol error: {detail}")
            }
            Self::MissedDigitalBreakpoint {
                scheduled_seconds,
                trial_seconds,
            } => write!(
                f,
                "analog trial at {trial_seconds:e} s stepped past digital breakpoint {scheduled_seconds:e} s"
            ),
            Self::InvalidBridge { detail } => write!(f, "invalid mixed-signal bridge: {detail}"),
            Self::BridgeIterationLimit { tick, limit } => write!(
                f,
                "mixed-signal bridges at tick {tick} did not settle within {limit} iterations"
            ),
            Self::BoundaryOscillation {
                tick,
                limit,
                within_one_timepoint,
                nets,
            } => {
                let what = if *within_one_timepoint {
                    "settle passes at one timepoint"
                } else {
                    "consecutive accepted timepoints"
                };
                write!(
                    f,
                    "the analog/digital boundary moved on {limit} {what} up to tick {tick}"
                )?;
                for net in nets {
                    write!(f, "; {net}")?;
                }
                write!(
                    f,
                    ". A boundary the analog solution moves and that moves the analog solution has \
                     no consistent value at one timepoint, so no smaller step resolves it; break \
                     the loop with a delay, a `connectrules` transition time, or analog hysteresis"
                )
            }
        }
    }
}

impl std::error::Error for MixedSignalError {}

impl From<DigitalRunError> for MixedSignalError {
    fn from(error: DigitalRunError) -> Self {
        match error {
            // A Stop or time limit that reached a settling time step is the
            // run's abort, not a failure of the design.
            DigitalRunError::Scheduler(SchedulerError::Aborted)
            | DigitalRunError::Evaluation {
                error: DigitalEvalError::Aborted,
                ..
            } => Self::Aborted,
            error => Self::Digital(error),
        }
    }
}

/// One payload of a mixed module's running state, shared with a capture of it
/// until something writes through the live handle.
///
/// This is `SharedXspiceInstance`'s idiom, generic because the mixed host has
/// several payloads with the same shape rather than one. A trial used to
/// capture its rollback by deep-copying the whole module — the digital host
/// with its store, scheduler, process slots and sensitivity index, and both
/// bridge tables — at every attempted timepoint, whether or not the trial went
/// on to touch any of it. Behind an [`Arc`] that capture is a reference-count
/// bump, and the copy is deferred to the first write through a handle the
/// capture still shares.
///
/// The image this produces is the image the deep copy produced.
/// [`Arc::make_mut`] copies whenever the pointer is shared, so an image that
/// aliases a payload observes every subsequent write on a fresh allocation and
/// never on its own; and writing is the only way to reach that path, because
/// [`Self::make_mut`] is the only mutable view. `DerefMut` is deliberately not
/// implemented, so every mutation site is spelled out.
///
/// Deferral is only worth having where the write is *conditional*. The analog
/// device is written by every trial without exception, so wrapping it in a
/// capture the trial immediately unshared bought nothing and cost a deep copy
/// per trial; it is captured by nothing on the trial path now — see
/// [`MixedSignalHost::analog`] — and stays in a cell only for the captures
/// that are genuinely rare, a host clone and a checkpoint.
#[derive(Clone)]
struct MixedCell<T>(Arc<T>, u64);

/// The source of [`MixedCell::revision`]: every write in the process takes
/// the next number, so two cells with one revision hold one payload image.
static MIXED_CELL_REVISIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_mixed_cell_revision() -> u64 {
    MIXED_CELL_REVISIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl<T: Clone> MixedCell<T> {
    fn new(value: T) -> Self {
        Self(Arc::new(value), next_mixed_cell_revision())
    }

    /// Which payload image this is: it changes on every mutable view taken,
    /// and a copy or a restored capture carries the one it was taken at.
    fn revision(&self) -> u64 {
        self.1
    }

    /// Take a mutable view, copying the payload first if a rollback image
    /// still shares it.
    ///
    /// Each copy this actually takes is counted, so `mixed_trial_copy_ratchet`
    /// can fail a change that puts the deep copies back.
    #[inline]
    fn make_mut(&mut self) -> &mut T {
        self.1 = next_mixed_cell_revision();
        let (value, copied) = settle_cost::make_mut_reporting_copy(&mut self.0);
        if copied {
            settle_cost::note_mixed_trial_deep_copy();
        }
        value
    }

    /// [`Self::make_mut`], refilling `spare` instead of allocating when the
    /// payload is shared.
    ///
    /// The image this produces is the one [`Self::make_mut`] produces, and is
    /// counted the same way. What it saves is the copying: the queues of the
    /// image a trial left behind a moment ago are refilled rather than freed
    /// and asked for again, and a table held in pages (`paged.rs`) takes
    /// only the pages the two images no longer share.
    #[inline]
    fn make_mut_recycling(&mut self, spare: &mut MixedSpare<T>) -> &mut T {
        if Arc::get_mut(&mut self.0).is_none()
            && let Some(mut image) = spare.0.take()
            && let Some(target) = Arc::get_mut(&mut image)
        {
            target.clone_from(&self.0);
            self.0 = image;
            settle_cost::note_mixed_trial_deep_copy();
        }
        self.make_mut()
    }

    /// Let go of this handle, keeping the payload as `spare` when this was
    /// the last handle to it, so nothing else can still observe it.
    fn retire(self, spare: &mut MixedSpare<T>) {
        let mut image = self.0;
        if Arc::get_mut(&mut image).is_some() {
            spare.0 = Some(image);
        }
    }
}

/// A spent [`MixedCell`] payload kept for [`MixedCell::make_mut_recycling`].
///
/// Only ever a payload no handle shares, and never cloned along with its
/// owner: a copy of the owner starts without one, so each spare is reachable
/// from exactly one place.
struct MixedSpare<T>(Option<Arc<T>>);

impl<T> Default for MixedSpare<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> Clone for MixedSpare<T> {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl<T> std::ops::Deref for MixedCell<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

/// One analog-to-digital bridge, carrying one bit of one discrete signal.
///
/// `positive` and `negative` are circuit-node ids; `0` is ground.
///
/// A bridge is per *bit* rather than per signal because a deck names one node
/// per conductor: an `input [7:0]` boundary is eight nets, so it is eight
/// bridges over one signal. `bit` is the position [`FourStateValue::bit`]
/// counts from the least significant end, which is where the discrete half's
/// own bit selects are resolved to — not the index the module names the bit
/// by, which on a `[7:4]` net is a different number and is what
/// [`AdcBridge::signal_name`] carries.
#[derive(Clone)]
struct AdcBridge {
    /// None for a root detector: the converter owns its external output.
    signal: Option<DigitalSignalId>,
    bit: u32,
    /// The boundary net's own spelling, carried so a boundary diagnostic can
    /// name it: the module's name for a scalar, and `name[bit]` for one bit of
    /// a vector, because two bits of one port are two nets and a diagnostic
    /// that called both `count` would name neither. `DacBridge` has carried
    /// one since it was written; this side needed one for the first time when
    /// a boundary that would not settle had to name its participants rather
    /// than only its instance.
    signal_name: String,
    positive: usize,
    negative: usize,
    low: f64,
    high: f64,
    /// Detect analog roots only; a shared converter owns the output driver.
    root_only: bool,
    threshold_behavior: crate::xspice::AnalogThresholdBehavior,
    converter_input: Option<(usize, String, usize)>,
    /// Which of the converter's thresholds on `converter_input`'s element
    /// this root detects, counted in declaration order; zero for the first
    /// and for every bridge that is not a root detector.
    converter_threshold: usize,
    /// Whether the converter decides by the crossing this root located,
    /// so the root may too; see [`CandidateLedger`]'s "located crossings".
    decides_by_located: bool,
    /// How long after its crossings the converter does nothing they caused;
    /// zero for every bridge that is not a root detector.
    quiet: crate::xspice::ThresholdQuiet,
}

impl AdcBridge {
    /// Where a boundary report places this bridge's net: its circuit node,
    /// `None` for a converter's input root, and no entry at all for the root
    /// on a converter elaboration inserted, whose deck net the converted
    /// port's own entry already names under the author's spelling.
    fn reported_node(&self) -> Option<Option<usize>> {
        if !self.root_only {
            Some(Some(self.positive))
        } else if crate::xspice::is_auto_bridge_name(&self.signal_name) {
            None
        } else {
            Some(None)
        }
    }

    fn driven_signal(&self) -> DigitalSignalId {
        self.signal
            .expect("a root-only detector does not publish a digital drive")
    }

    /// Apply the converter's own decision law, including hysteresis versus an
    /// unknown band and its rule at an exactly equal threshold.
    fn decision(
        &self,
        voltage: f64,
        previous: Option<f64>,
        held: Option<FourStateBit>,
    ) -> Option<(FourStateBit, f64)> {
        use crate::xspice::DigitalState;
        self.threshold_behavior
            .decision(
                voltage,
                previous,
                held.map(|bit| match bit {
                    FourStateBit::Zero => DigitalState::Zero,
                    FourStateBit::One => DigitalState::One,
                    _ => DigitalState::Unknown,
                }),
                self.low,
                self.high,
            )
            .map(|(state, threshold)| {
                (
                    match state {
                        DigitalState::Zero => FourStateBit::Zero,
                        DigitalState::One => FourStateBit::One,
                        _ => FourStateBit::Unknown,
                    },
                    threshold,
                )
            })
    }
}

/// One digital-to-analog Thevenin bridge, carrying one bit of one discrete
/// signal.
///
/// `positive` and `negative` are circuit-node ids; `0` is ground. `bit` is
/// read exactly as [`AdcBridge::bit`] is.
#[derive(Clone)]
struct DacBridge {
    signal: DigitalSignalId,
    bit: u32,
    signal_name: String,
    positive: usize,
    negative: usize,
    low: f64,
    high: f64,
    resistance: f64,
}

impl DacBridge {
    /// The analog level for a digital value that is neither 0 nor 1.
    ///
    /// IEEE 1364-2005 section 4.2.2 makes a `reg` without an initial
    /// assignment `x`, so a D/A bridge sees `x` at time zero in any design that
    /// does not initialise its output — which is most of them. Refusing there
    /// would make the common case unrunnable, so the boundary answers the way
    /// the `dac_bridge` code model answers it: the midpoint of the two levels,
    /// which is `out_undef`'s value exactly when both levels are given and it
    /// is not. See `xspice::models::bridges`'s `dac_bridge_out_undef`, and the
    /// same delegation in `engine::builder::connect_modules`.
    fn undefined_level(&self) -> f64 {
        self.low + (self.high - self.low) / 2.0
    }

    fn driven_level(&self, bit: FourStateBit) -> Option<f64> {
        match bit {
            FourStateBit::Zero => Some(self.low),
            FourStateBit::One => Some(self.high),
            FourStateBit::Unknown => Some(self.undefined_level()),
            FourStateBit::HighImpedance => None,
        }
    }
}

/// One continuous-net probe of Verilog-AMS LRM 2.4 section 7.3.3, wired to the
/// circuit.
///
/// `positive` and `negative` are one-based solution indices; `0` is the
/// reference. A potential uses a node difference. A flow uses its current
/// unknown against the reference, with `scale` preserving authored direction.
///
/// The plan names the probe's nets by the author's own identifiers, because the
/// analog levels and the discrete plan are lowered by two passes that share no
/// numbering. Resolving those names to circuit nodes is this table, built once
/// when the module is wired and never touched again — which is why it lives
/// beside the bridge declarations rather than in the rollback image.
#[derive(Clone)]
enum AnalogProbeWiring {
    Solution {
        positive: usize,
        negative: usize,
        scale: f64,
    },
    Variable {
        name: String,
        retained: bool,
    },
    /// A deck object outside the module, named by its absolute path
    /// (`$cds_get_analog_value`). The builder resolves it once every node and
    /// branch of the deck exists, and replaces this with a [`Self::Solution`].
    External {
        path: String,
        flow: bool,
        call: String,
    },
}

impl AnalogProbeWiring {
    fn sample(&self, solution: &[f64]) -> Option<f64> {
        match self {
            Self::Solution {
                positive,
                negative,
                scale,
            } => Some(
                scale * (node_voltage(solution, *positive) - node_voltage(solution, *negative)),
            ),
            Self::Variable { .. } | Self::External { .. } => None,
        }
    }
}

/// One `$cds_get_analog_value` read a mixed module makes, for the builder to
/// resolve against the deck.
#[doc(hidden)]
pub struct ExternalProbeRequest {
    /// Its slot in the module's probe table.
    pub slot: usize,
    /// The path as written: absolute from the deck root, `$root.` accepted.
    pub path: String,
    /// A branch current (`"flow"`) rather than a node potential.
    pub flow: bool,
    /// The call as the author wrote it, for a refusal.
    pub call: String,
}

/// The bridge declarations, fixed once the module is wired.
///
/// Separate from the moving state because a bridge is added before the first
/// trial and never during one, so a rollback image can share this table for
/// the whole run without ever copying it.
#[derive(Clone, Default)]
struct Bridges {
    adc: Vec<AdcBridge>,
    dac: Vec<DacBridge>,
}

/// A typed port that connects directly to the shared event domain. Electrical
/// conversion, when required, must be elaborated explicitly before enrollment.
#[derive(Clone)]
#[doc(hidden)]
pub struct EventPort {
    pub(crate) signal: DigitalSignalId,
    pub bit: Option<u32>,
    pub node: usize,
    pub direction: rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection,
    /// Existing unidirectional trace/bus label, independent of the private
    /// converter endpoint. Qualified event traces remain available as well.
    /// A real port has one too: the deck net its value is recorded under
    /// when elaboration moves the port onto a converter's endpoint.
    trace_node: Option<usize>,
    /// Whether this is a real input whose event net only a sample of the
    /// analog solution moves: every driver of the net is a code model that
    /// reads an analog input and no event input, a V-to-real converter, so
    /// the net changes only when the hybrid is evaluated at an accepted
    /// point. Set by [`MixedSignalHost::declare_analog_sampled_reals`]. See
    /// [`MixedSignalHost::candidate_steps_only_sampled_holds`].
    solution_sample: bool,
    /// The deck converter on the private endpoint, as a boundary diagnostic
    /// names it: `__rspice_auto_dac_0 (d2a)`. Wiring, set once the circuit's
    /// converters are known; see [`MixedSignalHost::name_boundary_crossings`].
    converter: Option<std::sync::Arc<str>>,
}

/// One instance's half of a held-equilibrium image; see
/// [`MixedSignalHost::equilibrium_image`].
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct HostEquilibriumImage {
    instance: String,
    topology: [u8; 32],
    adc_voltages: Vec<f64>,
    adc_decisions: Vec<Option<FourStateBit>>,
    adc_transition_times: Vec<Option<f64>>,
    probe_values: Vec<Option<f64>>,
}

/// One of a module's own A/D bridges, as a held-equilibrium threshold finding
/// reads it.
#[doc(hidden)]
pub struct BoundaryThreshold<'a> {
    /// The boundary net's spelling.
    pub signal: &'a str,
    pub positive: usize,
    pub negative: usize,
    pub low: f64,
    pub high: f64,
    /// Whether the bit the bridge publishes is X.
    pub undefined: bool,
}

impl EventPort {
    /// The bit and deck node of a port whose electrical side is a shared
    /// converter: elaboration moved its event endpoint off the deck node it
    /// was declared on. `None` for a real port, a bidirectional one, and a
    /// pure event connection, none of which a converter stands between.
    fn converted_bit(&self) -> Option<(u32, usize)> {
        let node = self.trace_node.filter(|node| *node != self.node)?;
        Some((self.bit?, node))
    }

    /// Whether this is an output a shared converter drives the deck from:
    /// the ports [`MixedSignalHost::converted_output_changed`] watches.
    fn is_converted_output(&self) -> bool {
        self.converted_bit().is_some()
            && self.direction
                == rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output
    }

    /// This port's bit as `digital` holds it; `None` for a port that names no
    /// bit or a signal `digital` does not hold.
    fn bit_in(&self, digital: &MixedDigital) -> Option<FourStateBit> {
        let bit = self.bit?;
        digital.read(self.signal).map(|value| value.bit(bit))
    }
}

/// One vector boundary port, as a bus over the deck nodes its bits landed on.
///
/// Declared where the module is wired, because that is the only place that
/// knows both halves of it: the range the module's author wrote, and the deck
/// nodes the X-card named for its bits. Everything downstream sees node ids
/// and would have to guess which of them were one word.
///
/// The engine turns this into a `DigitalBusDeclaration` when a run starts, by
/// naming the nodes; it is not that type here because a boundary sits eleven
/// layers below the result types and may not reach up for one.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct BoundaryBus {
    /// `<instance>.<port>` — the deck's name for the instance and the module's
    /// for the port, which is the only pair that is unique across a deck.
    pub name: String,
    /// Declared most significant index, exactly as the module wrote it.
    pub msb: i64,
    /// Declared least significant index, exactly as the module wrote it.
    pub lsb: i64,
    /// Circuit-node ids of the members, declared MSB first.
    pub members: Vec<usize>,
}

/// The solver inputs the host pushes into the analog device before it is
/// evaluated.
///
/// Mirrored here rather than read back off the device, because the host is
/// their only writer and the device publishes no getter for them. Small enough
/// to be `Copy`, which is what makes a trial able to carry the previous set
/// without allocating: putting these five back is the whole of what a rejected
/// trial owes the analog device — see [`MixedSignalHost::analog`].
#[derive(Clone, Copy)]
struct AnalogSolverInputs {
    analysis: u8,
    phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    initial_step: bool,
    final_step: bool,
    time_seconds: f64,
    timestep_seconds: f64,
    integration: IntegrationCoefficients,
    state_integration: IntegrationCoefficients,
}

impl AnalogSolverInputs {
    /// What [`VerilogADevice::try_begin_analysis`] leaves a fresh device
    /// holding: `VmContext::reset_analysis_state` zeroes the time and the
    /// timestep and deactivates the integration coefficients, and neither
    /// analysis-step flag is set until a trial sets one.
    const fn analysis_start(analysis: u8) -> Self {
        Self {
            analysis,
            phase: rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            initial_step: false,
            final_step: false,
            time_seconds: 0.0,
            timestep_seconds: 0.0,
            integration: IntegrationCoefficients::inactive(),
            state_integration: IntegrationCoefficients::inactive(),
        }
    }
}

/// The working vectors the trial machinery fills and empties.
///
/// One per host, kept across trials, because every one of these is written from
/// scratch by the pass that reads it and none of them outlives the call that
/// fills it. Allocating them per call made a settle cost a dozen `malloc`s to
/// answer a question about two bridges — the boundary tables are a handful of
/// entries wide, so the allocation dominated the arithmetic.
///
/// One of them is instead deliberately *longer*-lived than a trial and says so
/// on itself: [`CandidateLedger`] holds the facts about one candidate timepoint
/// that the solver's rolled-back Newton probes would otherwise erase, so it
/// lives where a probe cannot reach it and is keyed by the timestamp it belongs
/// to.
///
/// Held by value rather than behind a [`MixedCell`]: a capture must never see
/// one, and a host clone is welcome to start with empty ones.
#[derive(Clone, Default)]
struct TrialScratch {
    /// Each D/A bridge's driven bit before and after one boundary settle.
    ///
    /// Bits rather than [`FourStateValue`]s, which are two heap planes each.
    /// A bridge carries one bit of its signal, so its bit *is* what it drives
    /// and comparing bits is comparing what the analog side sees.
    dac_before: Vec<FourStateBit>,
    dac_after: Vec<FourStateBit>,
    /// Differential voltage each A/D bridge was sampled at.
    sampled: Vec<f64>,
    /// The continuous-net probe bank one settle sampled.
    probes: Vec<Option<f64>>,
    /// The bits one settle found moved, before they are composed into whole
    /// signal values: `(A/D bridge index, new bit)`, in bridge order.
    bit_drives: Vec<(usize, FourStateBit)>,
    /// The A/D transitions one settle publishes — one entry per *signal*, not
    /// per bit, because a vector boundary port publishes as one transition.
    drives: Vec<(DigitalSignalId, FourStateValue)>,
    /// The interpolated crossing times, paired with the bridge index.
    crossings: Vec<(usize, f64)>,
    /// Which of those crossings was dated at the trial's endpoint rather than
    /// interpolated. Parallel to `bit_drives` and `crossings`, and reordered
    /// with them by [`order_publications_by_crossing`].
    ///
    /// Per bridge rather than per trial because one pass can hold both kinds
    /// at once: a bridge that published *before* the discrete half's write
    /// keeps the instant the circuit gave it, while one found after that write
    /// is dated where its cause is. A trial-wide flag answers for both and is
    /// therefore wrong about one of them — see [`CandidateLedger`].
    endpoint_dated: Vec<bool>,
    /// The boundary histories an acceptance would produce, computed before
    /// anything is committed so a chattering boundary can still be refused.
    adc_history: Vec<BoundaryNetHistory>,
    dac_history: Vec<BoundaryNetHistory>,
    port_history: Vec<BoundaryNetHistory>,
    /// The candidate-scoped facts a rolled-back probe must not erase, held
    /// here for the life of one trial and parked on the circuit's scheduler
    /// between trials.
    ledger: CandidateLedger,
    /// The five vectors of the last finished trial, ready to be refilled.
    trial: TrialVectors,
}

/// The per-trial vectors, moved between [`TrialScratch`] and [`ActiveTrial`].
///
/// A trial's own bookkeeping is parallel to the bridge tables and to the probe
/// list, so every vector here is the same length on every trial of a run.
/// Passing them back and forth rather than allocating a set per trial is what
/// makes an opened trial cost no allocation at all.
#[derive(Clone, Default)]
struct TrialVectors {
    analog_events: Vec<analog_events::AnalogEventTrial>,
    analog_event_order: Vec<Vec<(usize, u32)>>,
    /// Ordinary published variables and reporting scalars need their pre-trial
    /// image for exact readback and checkpoint rollback.
    analog_evaluation: VerilogAEvaluationSnapshot,
    discrete_inputs: Vec<[f64; 2]>,
    transition_times: Vec<Option<f64>>,
    sampled_adc_voltages: Vec<f64>,
    adc_decisions: Vec<Option<FourStateBit>>,
    converter_samples: Vec<Option<f64>>,
    probe_values: Vec<Option<f64>>,
    adc_moved: Vec<bool>,
    dac_moved: Vec<bool>,
    /// Every D/A bridge's bit as the trial opened, before the discrete half
    /// was given the chance to run. Parallel to `bridges.dac`.
    ///
    /// The trial's own `dac_moved` is written at the *end* of a settle pass,
    /// which is after that pass has already had to decide how to date its A/D
    /// crossings. This is the same question asked early enough to answer that.
    dac_at_trial_start: Vec<FourStateBit>,
    /// Every discrete quantity an analog block reads, as the *store* held it
    /// when the trial opened. Parallel to `MixedSignalHost::discrete_inputs`.
    ///
    /// The other half of the same early question, for the other half of the
    /// digital-to-analog path: a variable the discrete half writes and the
    /// analog equations read moves the continuous problem exactly as a D/A
    /// bridge's level does, and moves it without any bridge bit changing.
    ///
    /// Read from the store rather than from the analog device, so what it
    /// answers is "did the *digital* world move this". The device's own copy
    /// (`discrete_inputs`, kept for rollback) is written by
    /// [`MixedSignalHost::sample_discrete_inputs`] at the end of a settle
    /// pass, which is again too late to date that pass's crossings with.
    discrete_at_trial_start: Vec<Option<f64>>,
    /// The drives that act from the first instant after the timepoint that
    /// moves them, as they stood once the activity due at the trial's own
    /// timepoint had run and before any crossing of the trial was published:
    /// every D/A bridge's bit, every event port's bit (a converted output's is
    /// the one compared) and every discrete read that takes its left limit.
    /// Parallel to `bridges.dac`, `MixedSignalHost::event_ports` and
    /// `MixedSignalHost::discrete_inputs`. See
    /// [`MixedSignalHost::digital_feedback_into_interval`].
    dac_after_endpoint: Vec<FourStateBit>,
    ports_after_endpoint: Vec<Option<FourStateBit>>,
    discrete_after_endpoint: Vec<Option<f64>>,
}

/// Everything a rejected trial has to put back.
///
/// The analog device is deliberately not in here; [`MixedSignalHost::analog`]
/// says why.
#[derive(Clone)]
struct MixedState {
    digital: MixedCell<MixedDigital>,
    initial_digital: Option<MixedCell<MixedDigital>>,
    bridges: MixedCell<Bridges>,
    /// Differential voltage each A/D bridge saw at the last accepted timepoint,
    /// which is the far end of the interval a threshold crossing is
    /// interpolated in. Parallel to `bridges.adc`.
    accepted_adc_voltages: Vec<f64>,
    /// Root detectors retain their comparator decision independently of the
    /// delayed value visible to HDL. Parallel to `bridges.adc`.
    accepted_adc_decisions: Vec<Option<FourStateBit>>,
    /// Interpolated analog time of each A/D bridge's most recent accepted
    /// transition, unquantized. Parallel to `bridges.adc`.
    accepted_adc_transition_times: Vec<Option<f64>>,
    /// The continuous-net potential each of the plan's probes read at the last
    /// accepted timepoint, parallel to `MixedSignalHost::analog_probes`.
    /// Scheduled activations sample the trial's candidate solution; this bank
    /// provides accepted history and the initial values of explicit host drives.
    accepted_probe_values: Vec<Option<f64>>,
    /// Recent accepted history of each A/D boundary net, parallel to
    /// `bridges.adc`.
    adc_history: Vec<BoundaryNetHistory>,
    /// Recent accepted history of each D/A boundary net, parallel to
    /// `bridges.dac`.
    dac_history: Vec<BoundaryNetHistory>,
    /// Recent accepted history of each event port, parallel to
    /// `MixedSignalHost::event_ports`. Only a converted port's entry is ever
    /// written: a shared converter stands between that port and the deck, so
    /// its bit is a boundary net in exactly the sense a bridge's is, and a loop
    /// closed through the converter moves it at every accepted timepoint. A
    /// pure event connection has no analog side to take part in one.
    port_history: Vec<BoundaryNetHistory>,
    accepted_tick: u64,
    accepted_time: f64,
    started: bool,
    /// Whether every step the accepted point took in a value the analog
    /// equations read was a sampled-and-held input's new sample
    /// ([`MixedSignalHost::candidate_steps_only_sampled_holds`]), which asks
    /// for no edge completion ([`MixedSignalHost::read_step_completion`]).
    ///
    /// Not in a checkpoint: a resumed run takes the completions its
    /// checkpoint recorded rather than asking again.
    accepted_steps_sampled_holds: bool,
    /// The last accepted edge of one of this module's own drives, which a
    /// terminal failure just after it names (`mixed/drive_edges.rs`).
    accepted_drive_edge: Option<drive_edges::DriveEdge>,
}

#[derive(Clone)]
struct ActiveTrial {
    observation_refinement: Option<f64>,
    start_digital: bool,
    /// Whether the discrete half moved something the analog equations read,
    /// anywhere in the circuit, inside this trial — a D/A bridge's bit or a
    /// discrete variable an analog block references, this instance's own or
    /// another enrolled instance's as the coordinator reports it.
    ///
    /// Such a movement steps the analog solution at the instant it happened.
    /// An A/D threshold the step then crosses was crossed *by that event*, at
    /// the tick it happened on, and is not a root the analog solver can go
    /// back and find inside the interval: no solution of that interval ever
    /// passed through the threshold. So the crossing is dated at the trial's
    /// endpoint and no refinement is asked for — the fourth question of this
    /// module's "three time bases" carries the argument in full.
    ///
    /// The predicate is the movement of a quantity the *analog* half reads,
    /// not "the discrete half ran". A divider, a counter or a state machine
    /// ticking inside this interval whose state no analog equation reads moves
    /// nothing continuous, and an analog input that crosses a threshold while
    /// one of them ticks was moved by the circuit — it keeps its interpolated
    /// crossing and its refinement, because dating it at the endpoint would be
    /// a setup/hold-class error on a sampling edge.
    ///
    /// Nor is a movement the activity due at the trial's own timepoint makes
    /// to a drive that acts from the first instant after it — a D/A bridge,
    /// a converted output, a discrete read that takes its left limit. The
    /// solution at that timepoint holds the drive from before it, so nothing
    /// the movement does reaches this interval: a clock edge landing on the
    /// step's end leaves an unrelated crossing inside the step its own
    /// instant. [`MixedSignalHost::digital_feedback_into_interval`] asks the
    /// question that way.
    ///
    /// What remains approximate: an A/D crossing the circuit causes in the
    /// same interval as a movement a crossing caused is still dated at that
    /// movement's tick. Both events are inside one step and no second solve
    /// can separate them, because re-solving lands on the movement again.
    digital_feedback: bool,
    /// Whether the drives the activity due at the trial's own timepoint left
    /// have been imaged into `TrialVectors::dac_after_endpoint` and its
    /// siblings: taken once, by the first settle pass, after that activity
    /// and before the trial publishes a crossing.
    endpoint_imaged: bool,
    /// Whether the analog solution itself stepped over this trial's interval:
    /// an ideal switch of the circuit changed state between the accepted
    /// point and this candidate. Its conductance changes at the candidate,
    /// where the step put the change, so an A/D threshold the solution then
    /// crosses was crossed by that change, as for `digital_feedback`: no
    /// solution of the interval passed through the threshold, and a chord
    /// across the step dates the crossing wherever the accepted sample sat
    /// relative to it. A comparator output resting near its converter's
    /// threshold puts that date one solver floor past the accepted point; a
    /// landing there finds the switch not yet changed, and the next interval
    /// changes it again at its own end. So the crossing is dated at the
    /// endpoint. The circuit reports it through
    /// [`MixedSignalHost::note_analog_step`].
    analog_step: bool,
    /// Whether the discrete half had an activation of its own due at or before
    /// this trial's tick when the trial opened.
    ///
    /// Read before the queue is drained, because draining it is what consumes
    /// the evidence: afterwards every activation this timepoint ran has left
    /// the wheel and the module looks as idle as a comparator that only ever
    /// reacts to its input. A boundary this trial moves is then the schedule's
    /// own move rather than the analog solution's, which is the one thing
    /// [`MAX_CONSECUTIVE_BOUNDARY_FLIPS`] must not count.
    ///
    /// An enrolled instance schedules into the circuit's shared queue and
    /// cannot see it from here, so for one of those this opens `false` and the
    /// coordinator reports the queue's own answer through
    /// [`MixedSignalHost::note_scheduled_activation`] — the same shape
    /// `digital_feedback` is given by
    /// [`MixedSignalHost::note_shared_digital_feedback`], and for the same
    /// reason.
    scheduled_activation: bool,
    /// The digital host as it stood when the trial opened — the whole of what
    /// a rejected trial has to put back.
    ///
    /// The rest of [`MixedState`] is not here because a trial cannot move it.
    /// The bridge tables are declarations, and `add_adc_bridge` and
    /// `add_dac_bridge` both `require_idle`, so no trial is open when one is
    /// added. The accepted bank — voltages, transition times, probe values,
    /// boundary histories, tick, time, `started` — is written at exactly one
    /// place, [`MixedSignalHost::accept_trial`], and every refusal that
    /// unwinds a trial there happens strictly before the first of those
    /// writes. Copying them into an image per trial was copying values no
    /// trial could have changed.
    rollback: MixedCell<MixedDigital>,
    /// The analog device's solver inputs as they stood when the trial opened.
    ///
    /// The device's *accepted* record needs no image, but these five inputs do:
    /// they are what a device carries between evaluations, and one of them —
    /// the timepoint — is encoded into a checkpoint. A rejected trial that left
    /// its own timepoint standing would make a restart image taken afterwards
    /// name a time the run never accepted.
    analog_inputs: AnalogSolverInputs,
    tick: u64,
    /// The highest tick this trial has published an A/D transition at.
    ///
    /// A crossing is dated by interpolating between the accepted solution and
    /// the candidate one, and every settle pass of a trial is a Newton
    /// iteration against a *different* candidate over that same interval: a
    /// root one of them finds can sit anywhere inside it, including before a
    /// crossing an earlier pass published and the discrete half has already
    /// run on. Dating that root on its own would set the store's clock back
    /// inside one trial — `$realtime` running backwards, an effect dated
    /// before the cause it followed — so its tick is clamped forward onto this
    /// mark, exactly as an interior crossing is clamped forward onto the
    /// trial's own tick. The instant is untouched either way: `$abstime` still
    /// reports where the root is.
    ///
    /// Trial-scoped, because a rejected trial takes its publications back with
    /// it, and an accepted one leaves the next trial a floored tick that is
    /// never below this mark — every crossing is interpolated inside
    /// `[time - dt, time]` and rounds no further than `ceil(time)`.
    published_tick: u64,
    time_seconds: f64,
    timestep_seconds: f64,
    /// Whether this trial was opened as a probe by
    /// [`MixedSignalHost::begin_trial_with_integration_rules`] and may never be committed.
    ///
    /// A solver assembles a residual at times that are not candidate accepted
    /// endpoints — an LTE probe, a static residual capture at a timepoint
    /// already committed — and each of those needs the module's continuous
    /// equations and its D/A levels stamped. A probe trial delivers exactly
    /// that and nothing else: [`MixedSignalHost::accept_trial`] refuses it by
    /// name, so no route to committing one exists to be taken by mistake.
    probe: bool,
    bridge_iterations: u32,
    /// Whether the last [`MixedSignalHost::settle_analog_bridges`] of this
    /// trial found the boundary quiet. `false` before the first one, so a
    /// trial accepted without sampling its bridges is refused rather than
    /// committed on an unexamined boundary.
    bridges_quiet: bool,
    /// This trial's own bookkeeping, borrowed from the host's scratch and
    /// handed back when the trial finishes.
    ///
    /// * `transition_times` — interpolated crossing times published during this
    ///   trial, parallel to `bridges.adc`, folded into the accepted state on
    ///   acceptance.
    /// * `sampled_adc_voltages` — differential voltage each A/D bridge was last
    ///   sampled at, parallel to `bridges.adc`. The last settle of the trial
    ///   that is accepted saw the accepted solution, so this becomes the far
    ///   end of the interval the next timepoint's crossings are interpolated
    ///   in — without the caller having to hand the accepted solution back a
    ///   second time.
    /// * `probe_values` — continuous-net probe values sampled during this
    ///   trial, parallel to `MixedSignalHost::analog_probes`, folded into the
    ///   accepted state on acceptance for the reason `sampled_adc_voltages` is.
    /// * `adc_moved` / `dac_moved` — whether any settle of this trial moved
    ///   each boundary net, parallel to `bridges.adc` and `bridges.dac`.
    vectors: TrialVectors,
}

/// Opaque, exact restart image for a settled mixed module.
///
/// It retains the event queue, sequence counter, process resumptions, deferred
/// updates, resolved drivers, bridge definitions, and accepted analog state.
#[derive(Clone)]
pub struct MixedSignalCheckpoint {
    source_digest: String,
    analog_checkpoint: VerilogADeviceCheckpoint,
    /// The analog device itself, carried beside its accepted-state checkpoint
    /// because it is no longer inside `state`.
    ///
    /// `analog_checkpoint` is what a restore *validates* against — device
    /// identity, resolved shape, and every accepted value — and this is what a
    /// restore installs. Both are needed and neither substitutes for the
    /// other: the checkpoint carries no compiled program, no topology and no
    /// solver caches by design, so it cannot reconstruct a device; and the
    /// device alone would let a restore install state into a host the payload
    /// does not belong to.
    analog: MixedCell<VerilogADevice>,
    /// The solver inputs that device is holding, so a resumed host and the host
    /// it resumed from agree about the timepoint the analog half last saw.
    analog_inputs: AnalogSolverInputs,
    state: MixedState,
    standalone: Option<Box<StandaloneExecution>>,
}

/// One compiled mixed module integrated with an outer transient solver.
///
/// `Clone` exists because [`CircuitData`](crate::CircuitData) is cloneable and
/// this now lives in it: an AC sweep hands each worker thread an independent
/// copy of the whole circuit. Cloning is cheap because every payload is behind
/// a [`MixedCell`], so a clone is three reference-count bumps and the copy is
/// deferred to the first write.
#[derive(Clone)]
pub struct MixedSignalHost {
    /// One normal analog evaluation shared by variable sampling and stamping.
    /// Candidate-only storage; every trial boundary invalidates its contents.
    prepared_analog: PreparedAnalogStamp,
    /// The deck's own name for this instance, carried so a refusal can say
    /// which X-card it is about rather than which module.
    instance: String,
    source_digest: String,
    resolution: TimeResolution,
    /// The module's continuous half, outside the trial's rollback image.
    ///
    /// A trial writes this device on every single attempt — the analysis type,
    /// the timepoint, the timestep, the companion coefficients, and then a
    /// Newton evaluation — so a capture taken beside it was unshared by the
    /// very next statement and the deferral bought nothing. It bought a deep
    /// copy per trial instead: 47,836 copies over the 43,017 trials of the
    /// sigma-delta benchmark, 29,701 of them for probe trials rolled back
    /// unconditionally, which was 14.5 % of that run spent copying a device to
    /// throw the copy away.
    ///
    /// Stateful analog operators evaluate their candidates from
    /// its own *committed* record — `filters::…::candidate_evaluation` opens
    /// with a clone of `self.committed`, the integration slots read
    /// `state_values_prev`, and `VmContext::apply_validated_advance_state` is
    /// the only writer that promotes a candidate into the accepted record. A
    /// trial reaches that promotion only through
    /// [`Self::accept_trial`], so a trial that is rejected leaves the accepted
    /// state bit-identical and leaves behind only candidate state that the
    /// next evaluation recomputes from the same accepted record. The small
    /// bank of externally supplied discrete variables is restored separately
    /// from `TrialVectors::discrete_inputs`, alongside scalar solver inputs.
    /// Ordinary evaluation variables also need their pre-trial scalar image:
    /// they are observable in readback/checkpoints even when they carry no
    /// accepted operator history. `TrialVectors::analog_evaluation` restores
    /// that bank without cloning the device or replaying its equations.
    ///
    /// The plain analog route has always relied on exactly this: a rejected
    /// transient timestep re-runs `prepare_veriloga_timepoint` and re-stamps
    /// every `VerilogADevice` in the circuit without restoring one, and every
    /// Newton iteration of an accepted step re-evaluates them in place. The
    /// mixed host was the outlier, paying for a stronger guarantee than the
    /// device's own contract needs. `a_rejected_trial_leaves_the_analog_device_
    /// accepted_state_untouched` pins the property this depends on.
    ///
    /// It keeps a [`MixedCell`] all the same, because the two captures that
    /// *are* rare still want the deferral: a host clone (a `CircuitData` copy)
    /// and a [checkpoint](Self::checkpoint).
    analog: MixedCell<VerilogADevice>,
    /// The analog half's small-signal linearization, measured once per
    /// operating point and kept for the [`MixedCell::revision`] it was
    /// measured from.
    small_signal: rspice_veriloga::small_signal::SmallSignalCache,
    /// The analog half's noise processes, kept the same way.
    noise: rspice_veriloga::small_signal::SmallSignalCache<
        Option<rspice_veriloga::small_signal::SmallSignalNoise>,
    >,
    /// The solver inputs [`Self::analog`] is currently holding.
    analog_inputs: AnalogSolverInputs,
    /// Whether the module's continuous half executes nothing: no
    /// contribution, branch, assignment, filter or noise source, and no
    /// internal node. Fixed by the compile.
    analog_idle: bool,
    state: MixedState,
    standalone: Option<Box<StandaloneExecution>>,
    /// The working vectors of the trial machinery, kept across trials.
    scratch: TrialScratch,
    /// What the analog half's evaluation at the solved candidate gave the
    /// estimate of the step's error, which is asked for after the trial was
    /// put back and its charges with it. See [`Self::keep_solved_step`].
    solved_step: SolvedStep,
    /// Whether [`Self::solved_step`] is of the last trial opened.
    solved_step_kept: bool,
    /// Digital processes start only after the circuit-wide analog initialization
    /// barrier. This is separate from the first accepted boundary trial.
    digital_started: bool,
    trial: Option<ActiveTrial>,
    /// Every continuous-net probe the discrete half declares, resolved to
    /// circuit nodes. Empty for a module whose processes read no analog value,
    /// which is what makes the whole cross-domain read path cost such a module
    /// nothing.
    analog_probes: Vec<AnalogProbeWiring>,
    discrete_inputs: Vec<DiscreteAnalogInput>,
    /// Analog-owned integer output ports; see `analog_drivers.rs`. Empty for
    /// every module whose analog body writes no port.
    analog_drivers: Vec<analog_drivers::AnalogDriver>,
    /// Every vector boundary port, as a bus over the deck nodes its bits
    /// landed on. Empty for a module whose discrete ports are all scalar,
    /// which is every module this route carried before vectors were bridged.
    ///
    /// Wiring data, not running state: it is fixed before the first trial and
    /// never read by one, so it sits beside the probe table rather than inside
    /// [`MixedState`].
    boundary_buses: Vec<BoundaryBus>,
    /// Each boundary node's deck name, for a boundary diagnostic. Wiring, set
    /// once the circuit is built; see [`Self::name_boundary_crossings`].
    boundary_net_names: std::sync::Arc<std::collections::BTreeMap<usize, String>>,
    event_ports: Vec<EventPort>,
    event_nodes: Vec<usize>,
    max_circuit_node: usize,
    max_bridge_iterations: u32,
    /// Smallest interval the analog solver is allowed to advance by, or zero
    /// when nothing has declared one. See [`Self::set_analog_step_floor`].
    analog_step_floor: f64,
    /// The default `absdelta` expression tolerance, which the module's own
    /// wheel takes when it starts; see
    /// [`MixedDigitalCoordinator::set_absdelta_expression_tolerance`].
    absdelta_expression_tolerance: f64,
}

#[derive(Clone, Copy, serde::Serialize)]
enum AnalogSelection {
    Bits { lsb: i64, width: u32, encoded: bool },
    Clog2,
}

#[derive(Clone)]
struct DiscreteAnalogInput {
    signal: DigitalSignalId,
    variable: usize,
    validity: usize,
    /// A packed projection applied before numeric conversion.
    selection: Option<AnalogSelection>,
    /// The digital event (an edge, or a change of value) an analog event
    /// control waits on. Such an input is a flag rather than a value; see
    /// `digital_edges.rs`.
    edge: Option<rspice_veriloga::canonical_ir::digital::AnalogDigitalEvent>,
    /// Whether this input is read inside an analog event body, which sees the
    /// value the open transient trial's digital activity settled rather than
    /// the left limit every other read takes. See
    /// [`DiscreteAnalogInput::reads_left_limit`].
    event_read: bool,
    signed: bool,
    real: bool,
    name: String,
    /// Whether this quantity is a real-valued port fed by a code model that
    /// samples the analog solution — a V-to-real converter, inserted or
    /// authored. Such a value is republished at every accepted point and is
    /// continuous across them, so its moves are not steps of the analog
    /// equations. Set by [`MixedSignalHost::declare_analog_sampled_reals`]
    /// once the circuit's code models are known.
    analog_sample: bool,
    /// Whether the analog equations read this value or its validity, directly
    /// or through the analog assignments that feed them
    /// (`VerilogADevice::equations_read_variable`). A value only a task or a
    /// dead assignment reads is still sampled into the device for that read,
    /// but its moves are no steps of the equations: they restart no
    /// integration and ask for no edge completion.
    feeds_equations: bool,
    /// Where the analog code reads this signal, `file:line` in source order,
    /// for a refusal of a read that found `x` or `z`.
    read_at: Vec<String>,
}

impl DiscreteAnalogInput {
    /// Shared by ordinary sampling and the circuit's Active-region exchange.
    fn four_state_value(&self, value: &FourStateValue) -> Option<f64> {
        if let Some(selection) = self.selection {
            let AnalogSelection::Bits {
                lsb,
                width,
                encoded,
            } = selection
            else {
                return rspice_veriloga::canonical_ir::digital_value::known_clog2(value)
                    .map(f64::from);
            };
            if !encoded && width > 31 {
                // A numeric selection of 32 bits or more (an extension beyond
                // Verilog-AMS 2023 Table 7-1) reads its unsigned value,
                // correctly rounded; a position outside the value is X.
                let msb = lsb.checked_add(i64::from(width - 1))?;
                return rspice_veriloga::canonical_ir::digital_value::part_select(value, msb, lsb)
                    .to_real(false)
                    .ok();
            }
            let mut selected = 0u32;
            let mut known = 0u32;
            for bit in 0..width {
                let position = lsb.checked_add(i64::from(bit))?;
                let position = u32::try_from(position).ok()?;
                match value.bit(position) {
                    FourStateBit::Zero => known |= 1 << bit,
                    FourStateBit::One => {
                        selected |= 1 << bit;
                        known |= 1 << bit;
                    }
                    // An unknown chunk bit keeps its IEEE 1364 aval (x 1, z 0)
                    // as its value bit, so a case comparison in the analog
                    // context tells x from z; every numeric read of the bit
                    // still refuses it, by its clear known bit.
                    FourStateBit::Unknown if encoded => selected |= 1 << bit,
                    _ if encoded => {}
                    _ => return None,
                }
            }
            if encoded {
                selected |= known << rspice_veriloga_runtime::array_index::PACKED_CHUNK_BITS;
            }
            return Some(f64::from(selected));
        }
        // Correctly rounded at any width, so a grouping of 32 bits or more
        // (an extension beyond Verilog-AMS 2023 Table 7-1) is exact below
        // 2^53. X or Z leaves the read unavailable.
        value.to_real(self.signed).ok()
    }

    /// Whether an open transient trial samples this input at its left limit:
    /// the value before the trial's digital activity (see
    /// [`left_limit_image`]).
    ///
    /// Every digital-to-analog path obeys one rule at a timepoint where a
    /// discrete value steps: the solution there is the left limit, and the new
    /// value acts from the first instant after it, so the step leaving the
    /// point restarts integration from it ([`MixedSignalHost::
    /// candidate_discontinuity`]). A D/A bridge drives that way, and so does
    /// every analog read of a discrete value, whatever reads it — `idt` and
    /// `laplace_*` integrate the old value up to the edge, a contribution
    /// charges a capacitor of the netlist from it — and through whatever
    /// variables the value flows on the way. Three reads are not steps of
    /// that kind and see the settled value: an analog event body's (it runs
    /// because of the activity), a digital edge flag (it *is* the activity),
    /// and a real a code model samples off the analog solution, which is
    /// continuous across the timepoint.
    fn reads_left_limit(&self) -> bool {
        !self.event_read && self.edge.is_none() && !self.analog_sample
    }

    /// The value and validity lanes the analog device holds for one sample.
    fn lanes(sampled: Option<f64>) -> [f64; 2] {
        [
            sampled.unwrap_or(0.0),
            f64::from(u8::from(sampled.is_some())),
        ]
    }

    fn sample(
        &self,
        analog: &mut VerilogADevice,
        sampled: Option<f64>,
    ) -> Result<bool, MixedSignalError> {
        let lanes = Self::lanes(sampled);
        let mut changed = false;
        for (slot, value) in [self.variable, self.validity].into_iter().zip(lanes) {
            if analog.discrete_state_value(slot).map(f64::to_bits) != Some(value.to_bits()) {
                analog
                    .sample_discrete_state(slot, value)
                    .map_err(analog_error)?;
                changed = true;
            }
        }
        Ok(changed)
    }
}

/// An exclusive reservation of one validated mixed candidate. A failed later
/// participant drops earlier reservations and unwinds their speculative state.
#[doc(hidden)]
pub struct PreparedMixedAcceptance<'a> {
    host: &'a mut MixedSignalHost,
    trial: Option<ActiveTrial>,
}

impl PreparedMixedAcceptance<'_> {
    #[doc(hidden)]
    pub fn commit(mut self) {
        let trial = self.trial.take().expect("unconsumed mixed acceptance");
        self.host.apply_prepared_acceptance(trial);
    }
}

impl Drop for PreparedMixedAcceptance<'_> {
    fn drop(&mut self) {
        if let Some(trial) = self.trial.take() {
            self.host.unwind(trial);
        }
    }
}

impl fmt::Debug for MixedSignalHost {
    /// Hand-written because neither the compiled analog device nor the digital
    /// host is `Debug`, and because the useful summary of a running mixed
    /// module is its identity and its boundary shape rather than its state.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MixedSignalHost")
            .field("instance", &self.instance)
            .field("source_digest", &self.source_digest)
            .field("adc_bridges", &self.state.bridges.adc.len())
            .field("dac_bridges", &self.state.bridges.dac.len())
            .field("accepted_time", &self.state.accepted_time)
            .field("trial_active", &self.trial.is_some())
            .finish()
    }
}

impl MixedSignalHost {
    /// Compile and start one module with a discrete execution plan. Its analog
    /// component may contain equations, procedural effects, or no work.
    /// `terminal_nodes` maps analog ports to the
    /// outer solver's circuit-node ids, where `0` is ground.
    /// An analog initialization control request is left for the caller to
    /// consume and prevents digital startup.
    pub fn compile(
        source: &str,
        module: Option<&str>,
        instance: &str,
        terminal_nodes: &[usize],
        scheduler_limits: SchedulerLimits,
    ) -> Result<Self, MixedSignalError> {
        let compiler = VerilogACompiler::new(CompilerOptions {
            enable_ams: true,
            ..CompilerOptions::default()
        });
        let runtime = compiler.compile_runtime(source, module).map_err(|error| {
            MixedSignalError::Compile {
                detail: error.to_string(),
            }
        })?;
        let mut host = Self::from_compiled(
            instance,
            Arc::new(runtime.model),
            &runtime.canonical_ir,
            terminal_nodes,
            scheduler_limits,
            &rspice_veriloga::NoPipelineControl,
        )?;
        host.begin_analog_analysis(2)?;
        if !host.analog.has_accepted_analog_tasks() {
            host.start_digital_execution()?;
        }
        Ok(host)
    }

    /// Construct one module without executing analog initializers or digital
    /// processes. The engine starts them at the analysis initialization barrier.
    ///
    /// This is the entry the deck route takes, and [`Self::compile`] is its
    /// composition with a compiler invocation. Splitting them is what lets a
    /// `.VERILOGA` include be compiled exactly once for a build: the engine's
    /// on-disk cache produces a `CompiledModel` and a
    /// [`CanonicalIrArtifact`](rspice_veriloga::canonical_ir::CanonicalIrArtifact)
    /// for every `.va` it reads, and a mixed module needs those same two
    /// artifacts rather than a second compile of the same text. Compiling twice
    /// would also be compiling under two different `CompilerOptions`, so the
    /// analog half a device stamped and the analog half a host stamped could
    /// differ without anything saying so.
    ///
    /// The `model` and `canonical_ir` pair must be the pair one compilation
    /// produced. That is checked, not assumed: `VerilogADevice` construction
    /// refuses a mismatched digest, and the engine's cache validates the pair
    /// before admitting it.
    #[doc(hidden)]
    pub fn from_compiled(
        instance: &str,
        model: Arc<rspice_veriloga::CompiledModel>,
        canonical_ir: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
        terminal_nodes: &[usize],
        scheduler_limits: SchedulerLimits,
        control: &dyn rspice_veriloga::PipelineControl,
    ) -> Result<Self, MixedSignalError> {
        let canonical_ir = rspice_veriloga::device::VerifiedArtifact::verify(canonical_ir.clone())
            .map_err(|found| MixedSignalError::Compile {
                detail: format!(
                    "analog device construction failed: {}",
                    found
                        .first()
                        .map_or("canonical artifact validation failed", |fault| fault
                            .message
                            .as_str(),)
                ),
            })?;
        let host = Self::from_compiled_with_analog_setup(
            instance,
            model,
            &canonical_ir,
            terminal_nodes,
            &[],
            scheduler_limits,
            Default::default(),
            control,
            &mut |device| {
                if device.num_internal_nodes() != 0 || device.num_branch_unknowns() != 0 {
                    Err("mixed model requires an owning circuit to allocate internal-node or branch-current solver indices".into())
                } else {
                    Ok(())
                }
            },
        )?;
        if let Some(request) = host.external_probe_requests().first() {
            return Err(MixedSignalError::InvalidBridge {
                detail: format!(
                    "`{}` names a deck object, and only a deck the module is built in can resolve it",
                    request.call
                ),
            });
        }
        Ok(host)
    }

    /// Bind internal-node and branch-current indices before cross-domain
    /// probes are resolved. The owning solver allocates these unknowns.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn from_compiled_with_analog_setup(
        instance: &str,
        model: Arc<rspice_veriloga::CompiledModel>,
        canonical_ir: &rspice_veriloga::device::VerifiedArtifact,
        terminal_nodes: &[usize],
        parameters: &[(&str, f64)],
        scheduler_limits: SchedulerLimits,
        simulation_parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
        control: &dyn rspice_veriloga::PipelineControl,
        setup: &mut dyn FnMut(&mut VerilogADevice) -> Result<(), String>,
    ) -> Result<Self, MixedSignalError> {
        if !canonical_ir.digital.has_executable_content() {
            return Err(MixedSignalError::Compile {
                detail: format!(
                    "module `{}` has no digital processes or drivers for the mixed host",
                    canonical_ir.mir.module_name
                ),
            });
        }
        if let Some(detail) =
            super::foreign_root_refusal(&canonical_ir.mir.module_name, &canonical_ir.digital)
        {
            return Err(MixedSignalError::Compile { detail });
        }

        let analog_idle = model.assignment_steps.is_empty()
            && model.stamp_programs.is_empty()
            && model.branch_sources.is_empty()
            && model.internal_nodes == 0
            && model.laplace_filters.is_empty()
            && model.zi_filters.is_empty()
            && model.noise_sources.is_empty();
        // The same backend selection the device builder makes. A mixed module
        // is one more Verilog-A instance as far as the continuous half is
        // concerned, so it must not reach a different runtime than the analog
        // instance beside it would.
        let analog = VerilogADevice::try_new_shared_with_simulation_parameters_and_control(
            instance,
            model,
            Some(canonical_ir),
            terminal_nodes,
            parameters,
            simulation_parameters,
            control,
        );
        let mut analog = analog.map_err(|error| MixedSignalError::Compile {
            detail: format!("analog device construction failed: {error}"),
        })?;
        setup(&mut analog).map_err(|detail| MixedSignalError::Compile { detail })?;
        if (0..analog.num_internal_nodes()).any(|index| {
            analog
                .internal_node_index(index)
                .is_none_or(|node| node == 0)
        }) || (0..analog.num_branch_unknowns()).any(|index| {
            analog
                .branch_current_index(index)
                .is_none_or(|node| node == 0)
        }) {
            return Err(MixedSignalError::Compile {
                detail:
                    "mixed model topology contains unbound internal-node or branch-current indices"
                        .into(),
            });
        }

        let analog_probes = wire_analog_probes(canonical_ir, &analog)?;
        let signals_by_name: std::collections::HashMap<_, _> = canonical_ir
            .digital
            .signals
            .iter()
            .map(|signal| (signal.name.as_str(), signal))
            .collect();
        let selections: std::collections::HashMap<_, _> = canonical_ir
            .hir
            .discrete_selections
            .iter()
            .map(|selection| (selection.value, selection))
            .collect();
        let edges: std::collections::HashMap<_, _> = canonical_ir
            .hir
            .discrete_edges
            .iter()
            .map(|edge| (edge.value, edge.edge))
            .collect();
        let discrete_inputs = canonical_ir
            .hir
            .discrete_inputs
            .iter()
            .map(|[value, validity]| {
                let selection = selections.get(value);
                let edge = edges.get(value).copied();
                let signal_name = canonical_ir
                    .hir
                    .discrete_bindings
                    .get(value)
                    .ok_or_else(|| MixedSignalError::Compile {
                        detail: "discrete input signal binding is missing".into(),
                    })?
                    .as_str();
                let signal =
                    signals_by_name
                        .get(signal_name)
                        .ok_or_else(|| MixedSignalError::Compile {
                            detail: format!("discrete input `{signal_name}` has no signal binding"),
                        })?;
                Ok(DiscreteAnalogInput {
                    signal: signal.id,
                    variable: usize::from(*value),
                    validity: usize::from(*validity),
                    selection: selection.map(|selection| {
                        if selection.clog2 {
                            AnalogSelection::Clog2
                        } else {
                            AnalogSelection::Bits {
                                lsb: selection.lsb,
                                width: selection.width,
                                encoded: selection.encoded,
                            }
                        }
                    }),
                    edge,
                    event_read: canonical_ir.hir.discrete_event_reads.contains(value),
                    // A narrow packed grouping is zero-extended whatever its
                    // signedness (Verilog-AMS 2023 Table 7-1); one of 32 bits
                    // or more keeps the sign it was declared with.
                    signed: selection.is_none()
                        && (signal.integer || (signal.width > 31 && signal.signed)),
                    real: signal.kind.is_real(),
                    name: signal.name.to_string(),
                    analog_sample: false,
                    feeds_equations: analog.equations_read_variable(usize::from(*value))
                        || analog.equations_read_variable(usize::from(*validity)),
                    read_at: canonical_ir
                        .hir
                        .discrete_reads
                        .iter()
                        .filter(|read| read.signal.as_str() == signal_name)
                        .map(|read| {
                            // Named without its directory, as a process is.
                            let file = std::path::Path::new(read.origin.file.as_str())
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or(read.origin.file.as_str());
                            format!("{file}:{}", read.origin.line)
                        })
                        .fold(Vec::new(), |mut lines, line| {
                            if !lines.contains(&line) {
                                lines.push(line);
                            }
                            lines
                        }),
                })
            })
            .collect::<Result<Vec<_>, MixedSignalError>>()?;
        let max_circuit_node = analog_solver_nodes(&analog).max().unwrap_or(0);

        let resolution = TimeResolution::new(canonical_ir.digital.timing.precision_exponent)
            .map_err(DigitalRunError::from)?;
        let max_bridge_iterations = scheduler_limits.max_delta_cycles_per_tick.max(1);
        let mut digital = DigitalHost::new(&canonical_ir.digital, resolution, scheduler_limits);
        let dependencies: Vec<_> = analog_probes
            .iter()
            .enumerate()
            .filter(|(_, probe)| matches!(probe, AnalogProbeWiring::Variable { .. }))
            .map(|(index, _)| {
                (
                    DigitalAnalogProbeId::from(index),
                    discrete_inputs.iter().map(|input| input.signal).collect(),
                )
            })
            .collect();
        digital.bind_analog_variable_inputs(&dependencies)?;
        // Physical probes start at the unsolved zero vector; retained variable
        // samples remain unavailable until normal analog evaluation publishes
        // them. Candidate-driven activation refreshes this bank before running
        // any process that reads an analog value.
        let initial_probe_values = analog_probes
            .iter()
            .map(|probe| probe.sample(&[]))
            .collect::<Vec<_>>();
        digital.sample_analog_probes(&initial_probe_values);
        let analog_drivers = analog_drivers::wire(canonical_ir)?;
        let source_digest = canonical_ir.metadata.source_digest.to_string();
        let mut host = Self {
            prepared_analog: PreparedAnalogStamp::default(),
            standalone: None,
            instance: instance.to_string(),
            source_digest,
            resolution,
            analog: MixedCell::new(analog),
            analog_idle,
            small_signal: Default::default(),
            noise: Default::default(),
            analog_inputs: AnalogSolverInputs::analysis_start(2),
            state: MixedState {
                digital: MixedCell::new(MixedDigital::Owned(Box::new(digital))),
                initial_digital: None,
                bridges: MixedCell::new(Bridges::default()),
                accepted_adc_voltages: Vec::new(),
                accepted_adc_decisions: Vec::new(),
                accepted_adc_transition_times: Vec::new(),
                accepted_probe_values: initial_probe_values,
                adc_history: Vec::new(),
                dac_history: Vec::new(),
                port_history: Vec::new(),
                accepted_tick: 0,
                accepted_time: 0.0,
                started: false,
                accepted_steps_sampled_holds: false,
                accepted_drive_edge: None,
            },
            scratch: TrialScratch::default(),
            solved_step: SolvedStep::default(),
            solved_step_kept: false,
            digital_started: false,
            trial: None,
            analog_probes,
            discrete_inputs,
            analog_drivers,
            boundary_buses: Vec::new(),
            boundary_net_names: std::sync::Arc::default(),
            event_ports: Vec::new(),
            event_nodes: Vec::new(),
            max_circuit_node,
            max_bridge_iterations,
            analog_step_floor: 0.0,
            absdelta_expression_tolerance: 0.0,
        };
        host.watch_own_digital_edges();
        Ok(host)
    }

    /// The reads of deck objects outside this module, by path, that the
    /// builder has still to resolve.
    #[doc(hidden)]
    pub fn external_probe_requests(&self) -> Vec<ExternalProbeRequest> {
        self.analog_probes
            .iter()
            .enumerate()
            .filter_map(|(slot, probe)| match probe {
                AnalogProbeWiring::External { path, flow, call } => Some(ExternalProbeRequest {
                    slot,
                    path: path.clone(),
                    flow: *flow,
                    call: call.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Bind the read in probe slot `slot` to one-based solution index
    /// `index`: a node's potential, or a branch's current. Called once every
    /// node and branch of the deck exists, so the index is final.
    #[doc(hidden)]
    pub fn bind_external_probe(&mut self, slot: usize, index: usize) {
        debug_assert!(matches!(
            self.analog_probes.get(slot),
            Some(AnalogProbeWiring::External { .. })
        ));
        if let Some(probe) = self.analog_probes.get_mut(slot) {
            *probe = AnalogProbeWiring::Solution {
                positive: index,
                negative: 0,
                scale: 1.0,
            };
            self.max_circuit_node = self.max_circuit_node.max(index);
            // As every physical probe starts: at the unsolved zero vector.
            if let Some(value) = self.state.accepted_probe_values.get_mut(slot) {
                *value = Some(0.0);
            }
        }
    }

    /// Reset both domains for a fresh analysis, retaining compiled code and
    /// bridge wiring. CircuitData stages hosts before publishing this reset.
    pub(crate) fn begin_analog_analysis(&mut self, analysis: u8) -> Result<(), MixedSignalError> {
        self.begin_analog_analysis_in_phase(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
        )
    }

    #[doc(hidden)]
    pub fn begin_analog_analysis_in_phase(
        &mut self,
        analysis: u8,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("begin an analysis")?;
        self.prepared_analog.invalidate();
        self.analog
            .make_mut()
            .try_begin_analysis_in_phase(analysis, phase)
            .map_err(analog_error)?;
        self.analog_inputs = AnalogSolverInputs::analysis_start(analysis);
        self.analog_inputs.phase = phase;
        self.state.digital = MixedCell::new(self.state.digital.fresh());
        if let Some(standalone) = &mut self.standalone {
            standalone.reset();
        }
        self.state.initial_digital = None;
        self.state.accepted_adc_voltages.fill(0.0);
        self.state.accepted_adc_decisions.fill(None);
        self.state.accepted_adc_transition_times.fill(None);
        for (slot, probe) in self
            .state
            .accepted_probe_values
            .iter_mut()
            .zip(&self.analog_probes)
        {
            *slot = probe.sample(&[]);
        }
        self.state.adc_history.fill(BoundaryNetHistory::default());
        self.state.dac_history.fill(BoundaryNetHistory::default());
        self.state.port_history.fill(BoundaryNetHistory::default());
        self.state.accepted_tick = 0;
        self.state.accepted_time = 0.0;
        self.state.started = false;
        self.state.accepted_steps_sampled_holds = false;
        self.state.accepted_drive_edge = None;
        self.digital_started = false;
        self.scratch.ledger.clear();
        Ok(())
    }

    #[doc(hidden)]
    pub fn set_temperature(&mut self, temperature: f64) -> Result<(), MixedSignalError> {
        self.require_idle("configure temperature")?;
        self.prepared_analog.invalidate();
        self.analog
            .make_mut()
            .try_set_temperature(temperature)
            .map_err(analog_error)
    }

    /// Give the continuous half's `$vt` the k/q the run's dialect gives
    /// Verilog-A, as a plain `VerilogADevice` beside it reads.
    #[doc(hidden)]
    pub fn set_thermal_voltage_per_kelvin(
        &mut self,
        thermal_voltage_per_kelvin: f64,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("configure k/q")?;
        self.prepared_analog.invalidate();
        self.analog
            .make_mut()
            .try_set_thermal_voltage_per_kelvin(thermal_voltage_per_kelvin)
            .map_err(analog_error)
    }

    /// Set the instance multiplicity (`m=` / `$mfactor`) of the module's
    /// continuous half: it stamps as m parallel copies, which is the same
    /// factor a plain `VerilogADevice` beside it applies, applied by the same
    /// device method. Every stamping entry — [`Self::stamp`], the prepared
    /// path it takes when a process reads an analog variable, and
    /// [`Self::stamp_static_dae`] — reaches the analog half through that
    /// device, so there is one place to scale and this is it.
    ///
    /// What it does *not* scale is the boundary. The discrete half has no
    /// multiplicity to begin with, and neither do the D/A bridges: a bridge
    /// here is this route's stand-in for the connect module clause 7 would
    /// insert on the net, built from the deck's supply and the XSPICE bridge
    /// library's source resistance — the very numbers an explicit `d2a`
    /// A-card instance beside it would use. That instance would not inherit
    /// an X-card's `m`, and the analog route has no bridge to scale at all,
    /// so scaling one here would be a rule the plain Verilog-A carve-out does
    /// not have. It would also change only how stiffly the boundary is driven
    /// rather than what it drives, which is not a module contribution.
    #[doc(hidden)]
    pub fn set_multiplicity(&mut self, multiplicity: f64) -> Result<(), MixedSignalError> {
        self.require_idle("configure multiplicity")?;
        self.prepared_analog.invalidate();
        self.analog
            .make_mut()
            .try_set_multiplicity(multiplicity)
            .map_err(analog_error)
    }

    #[doc(hidden)]
    pub fn visit_equation_abstols(&self, current_abstol: f64, visit: impl FnMut(usize, f64)) {
        self.analog.visit_equation_abstols(current_abstol, visit);
    }

    #[doc(hidden)]
    pub fn one_step_dae_split_safe(&self) -> bool {
        self.analog.one_step_dae_split_safe()
    }

    #[doc(hidden)]
    pub fn requires_nodeset_phase(&self) -> bool {
        self.analog.requires_nodeset_phase()
    }

    #[doc(hidden)]
    pub fn set_analog_analysis_phase(
        &mut self,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("configure analysis phase")?;
        self.prepared_analog.invalidate();
        self.analog
            .make_mut()
            .try_set_analysis_phase(phase)
            .map_err(analog_error)?;
        self.analog_inputs.phase = phase;
        Ok(())
    }

    /// Start digital processes after every analog initializer has completed and
    /// its accepted control calls have been handled by the analysis host.
    #[doc(hidden)]
    pub fn start_digital_execution(&mut self) -> Result<(), MixedSignalError> {
        self.require_idle("start digital execution")?;
        if self.analog.has_accepted_analog_tasks() {
            return Err(MixedSignalError::TrialProtocol {
                detail: "analog initialization tasks must be handled before digital execution"
                    .into(),
            });
        }
        if !self.digital_started {
            if !self.state.digital.is_view() && !self.state.digital.plan().absdelta.is_empty() {
                let mut coordinator = shared::MixedDigitalCoordinator::enroll(
                    std::slice::from_mut(self),
                    &Default::default(),
                    &rspice_veriloga::NoPipelineControl,
                )?;
                coordinator.set_absdelta_expression_tolerance(self.absdelta_expression_tolerance);
                self.standalone = Some(Box::new(StandaloneExecution::new(coordinator)));
            }
            if !self.analog_probes.is_empty() {
                self.state.initial_digital = Some(self.state.digital.clone());
            }
            let digital = self.state.digital.make_mut();
            digital.sample_analog_probes(&self.state.accepted_probe_values);
            if self.analog_probes.is_empty() {
                digital.start()?;
            } else {
                // Initial processes that read analog quantities must wait for
                // the time-zero candidate, just like a later scheduled read.
                digital.prepare_start()?;
            }
            if let Some(standalone) = &mut self.standalone {
                standalone.start()?;
            }
            self.digital_started = true;
        }
        Ok(())
    }

    /// The deck's name for this instance.
    #[doc(hidden)]
    pub fn instance_name(&self) -> &str {
        &self.instance
    }

    /// The design this instance runs as its own module compiled it, with
    /// the names and declarations of its signals before linking renamed
    /// them.
    #[doc(hidden)]
    pub fn digital_plan(&self) -> &rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan {
        self.state.digital.plan()
    }

    /// Name the discrete quantities an analog read refused as unknown.
    ///
    /// The analog code checks a discrete value's validity lane where it reads
    /// it and refuses with one fixed sentence, the same on every backend,
    /// naming neither the quantity nor the time. The host knows both: every
    /// analog-read input whose lane holds "unknown" at the failed evaluation
    /// is named with its four-state value and the lines that read it.
    #[doc(hidden)]
    pub fn explain_analog_refusal(&self, error: MixedSignalError) -> MixedSignalError {
        const UNKNOWN_READ: &str = "analog read of discrete input has an X, Z, or non-finite value";
        let MixedSignalError::Analog { detail } = &error else {
            return error;
        };
        if !detail.contains(UNKNOWN_READ) {
            return error;
        }
        let unknown: Vec<String> = self
            .discrete_inputs
            .iter()
            .filter(|input| self.analog.discrete_state_value(input.validity) == Some(0.0))
            .map(|input| {
                let value = self.state.digital.read(input.signal).map(|value| {
                    let bits: String = (0..value.width())
                        .rev()
                        .map(|bit| match value.bit(bit) {
                            FourStateBit::Zero => '0',
                            FourStateBit::One => '1',
                            FourStateBit::Unknown => 'x',
                            FourStateBit::HighImpedance => 'z',
                        })
                        .collect();
                    match bits.as_bytes() {
                        [first, rest @ ..] if rest.iter().all(|bit| bit == first) => {
                            char::from(*first).to_string()
                        }
                        _ => format!("{}'b{bits}", value.width()),
                    }
                });
                let named = match value {
                    Some(value) => format!("`{}` = {value}", input.name),
                    None => format!("`{}`", input.name),
                };
                // The analog code refuses without saying which read it was,
                // so every line that reads the quantity is named.
                if input.read_at.is_empty() {
                    named
                } else {
                    format!("{named} (read at {})", input.read_at.join(", "))
                }
            })
            .collect();
        if unknown.is_empty() {
            return error;
        }
        MixedSignalError::Analog {
            detail: format!(
                "at {} the analog block read a discrete value that is x or z: {}; a continuous \
                 quantity has no x or z level, so every bit an analog expression reads must be \
                 0 or 1 when it reads it (Verilog-AMS LRM 2.4 section 7.3.2), and only `===`, \
                 `!==` and `case` compare an x or z bit, which maps it to a level",
                si_seconds(self.analog_inputs.time_seconds),
                unknown.join(", ")
            ),
        }
    }

    /// The tick this instance's HDL runs on: its design's finest `timescale`
    /// precision, or the linked design's when the deck links instances.
    #[doc(hidden)]
    pub fn time_resolution(&self) -> TimeResolution {
        self.resolution
    }

    #[doc(hidden)]
    pub fn set_simulation_parameters(
        &mut self,
        parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
    ) {
        self.prepared_analog.invalidate();
        self.analog.make_mut().set_simulation_parameters(parameters);
    }

    #[doc(hidden)]
    pub fn analog_device(&self) -> &VerilogADevice {
        &self.analog
    }

    /// Keep what this trial's evaluation gave the estimate of the step's
    /// error.
    ///
    /// Two trials do, and both evaluate the solved candidate itself: the one
    /// that proves its residual, which is the last load of the step, and the
    /// candidate inspection where it opens a trial of its own. Any trial
    /// opened later drops it, so an estimate never reads another attempt's
    /// charges: a retry, a restart and a resumed run all solve first.
    pub(crate) fn keep_solved_step(&mut self) {
        if self.analog.has_step_estimate() {
            self.analog.keep_solved_step(&mut self.solved_step);
            self.solved_step_kept = true;
        }
    }

    /// What [`Self::keep_solved_step`] kept of the last trial opened. `None`
    /// means that the error of the step cannot be formed. A module with
    /// nothing to estimate keeps nothing and says so.
    pub(crate) fn solved_step(&self) -> Option<&SolvedStep> {
        (self.solved_step_kept || !self.analog.has_step_estimate()).then_some(&self.solved_step)
    }

    pub(crate) fn plan_delay_inputs<'a>(
        &mut self,
        stop: f64,
        driven: impl Fn(usize) -> &'a rspice_veriloga::device::DelayDriver<'a>,
    ) {
        if self.analog.has_delays() {
            self.analog.make_mut().plan_delay_inputs(stop, driven);
        }
    }

    pub(crate) fn stage_delay_corners(
        &mut self,
        source: bool,
        arrival: bool,
    ) -> Result<(), MixedSignalError> {
        if self.analog.has_delays() {
            self.analog
                .make_mut()
                .stage_delay_corners(source, arrival)
                .map_err(analog_error)?;
        }
        Ok(())
    }

    /// The analog half's small-signal linearization at `operating_point`,
    /// for the analysis whose runtime code is `analysis`, at the circuit's
    /// point time `time`.
    ///
    /// The analog half is the same runtime device as a plain instance and
    /// linearizes the same way, at the held equilibrium: its discrete inputs
    /// are state slots of the device, frozen in the copy measured, so the
    /// digital half contributes no derivative. Measured on the first ask and
    /// kept until the analog half changes.
    pub(crate) fn small_signal_model(
        &self,
        analysis: u8,
        time: f64,
        operating_point: &[f64],
    ) -> Result<std::sync::Arc<[rspice_veriloga::small_signal::SmallSignalModel]>, String> {
        let instance = &self.instance;
        self.small_signal.get_or_measure(
            analysis,
            self.analog.revision(),
            time,
            operating_point,
            || {
                crate::device::veriloga::record_small_signal();
                let mut linearized = (*self.analog).clone();
                linearized.try_set_analysis_type(analysis).map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{instance}' small-signal analysis setup failed: {error}"
                    )
                })?;
                // The host's own solver inputs hold the time of its last
                // trial; the linearization reads the circuit's point time,
                // as the runtime devices do.
                linearized.try_set_time(time).map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{instance}' small-signal time setup failed: {error}"
                    )
                })?;
                let model = linearized
                    .try_small_signal_model(operating_point)
                    .map_err(|error| {
                        format!(
                            "mixed Verilog-AMS instance '{instance}' small-signal stamping failed: {error}"
                        )
                    })?;
                Ok(vec![model])
            },
        )
    }

    /// The analog half's noise processes at `operating_point`, as `measure`
    /// measures them, measured on the first ask and kept until the analog
    /// half changes.
    pub(crate) fn noise_model<E>(
        &self,
        operating_point: &[f64],
        measure: impl FnOnce(
            &VerilogADevice,
        )
            -> Result<Option<rspice_veriloga::small_signal::SmallSignalNoise>, E>,
    ) -> Result<std::sync::Arc<[Option<rspice_veriloga::small_signal::SmallSignalNoise>]>, E> {
        self.noise
            .get_or_measure(3, self.analog.revision(), 0.0, operating_point, || {
                Ok(vec![measure(&self.analog)?])
            })
    }

    /// The warnings the analog half's file table raised at accepted points.
    pub(crate) fn take_analog_file_warnings(&mut self) -> Vec<String> {
        if !self.analog.has_analog_files() {
            return Vec::new();
        }
        self.analog.make_mut().take_analog_file_warnings()
    }

    /// Give the analog half what its value-returning system functions read
    /// from the run, over the run's files the digital design shares.
    pub(crate) fn configure_analog_hdl(
        &mut self,
        config: &crate::config::HdlRunConfig,
        files: &super::effects::files::HdlFileOptions,
    ) -> Result<(), String> {
        if self.analog.analog_system_sites().is_empty() {
            return Ok(());
        }
        self.prepared_analog.invalidate();
        super::effects::analog::configure_device(self.analog.make_mut(), config, files)
    }

    /// Instantaneous D/A level or impedance changes, and a discrete value the
    /// analog equations read changing under them, cannot be compared with
    /// smooth analog history. Report the final candidate's actual electrical
    /// change, including Z release, to the integration restart contract. A
    /// purely event-connected bit, an intermediate delta glitch, and a value
    /// only a task or a dead assignment reads add none.
    #[doc(hidden)]
    pub fn candidate_discontinuity(&self) -> bool {
        if self.analog.discontinuity_rising() || self.converted_output_changed() {
            return true;
        }
        let Some(trial) = &self.trial else {
            return false;
        };
        // A quantity the discrete half writes has no value between two of its
        // own, so whatever moved it this candidate moved the analog equations
        // by a step, and the step is the digital half's. A real is no
        // exception when a process or an event wrote it: `gain = 2.0` steps
        // the source exactly as `gain = 2` does, and leaving it to the
        // truncation estimate walked the step down into the edge one halving
        // at a time. The exception is a real a code model samples off the
        // analog solution — a V-to-real converter republishes a sample at
        // every point, continuous at the timepoints, and naming each one a
        // discontinuity would restart integration at every one of them.
        // And a value the equations never read steps nothing: one only a
        // `$strobe` reads would otherwise restart integration at every write.
        let read_moved = self
            .discrete_inputs
            .iter()
            .zip(&trial.vectors.discrete_at_trial_start)
            .any(|(input, was)| {
                !input.analog_sample
                    && input.feeds_equations
                    && read_discrete_input(&self.state, input).map(f64::to_bits)
                        != was.map(f64::to_bits)
            });
        read_moved || self.dac_level_moved(trial)
    }

    /// Whether some D/A bridge drives a different level than when `trial`
    /// opened.
    fn dac_level_moved(&self, trial: &ActiveTrial) -> bool {
        self.state.bridges.dac.iter().any(|bridge| {
            let level = |digital: &MixedDigital| {
                bridge.driven_level(
                    digital
                        .read(bridge.signal)
                        .map_or(FourStateBit::HighImpedance, |value| value.bit(bridge.bit)),
                )
            };
            level(&trial.rollback) != level(&self.state.digital)
        })
    }

    /// Whether every step [`Self::candidate_discontinuity`] reports for the
    /// open trial is a sampled-and-held input's new sample.
    ///
    /// A process that copies a V-to-real sample, `always @(r) x = r`, holds
    /// the analog solution sampled at each accepted point; a contribution that
    /// reads `x` sees it as a zero-order hold. Each new sample steps the value
    /// the equations read, by an amount of the order of the step that led to
    /// it, so integration restarts from the point at order one. But the step
    /// has no instant of its own to resolve: it is not a source corner, a
    /// digital edge or the end of a delay, and the hold changes at every
    /// accepted point. Treated as an edge, with a completion a picosecond
    /// later and a tenth of the approach after it, each completion took a new
    /// sample and the steps shrank below the tick. So the step leaving the
    /// point is the one the truncation error asks for, and no completion is
    /// requested ([`Self::read_step_completion`]).
    ///
    /// The case is told by its origin. With nothing scheduled at this tick
    /// when the trial opened ([`ActiveTrial::scheduled_activation`]), no A/D
    /// or D/A bridge or converted port moved, and no `$discontinuity`, the
    /// discrete half ran only because an event input of this module moved. If
    /// every input that moved is one only the analog solution's sample moves
    /// ([`EventPort::solution_sample`]), the chain began with that sampling
    /// call at the accepted point, and every value it stepped is a sample
    /// held.
    #[doc(hidden)]
    pub fn candidate_steps_only_sampled_holds(&self) -> bool {
        self.trial
            .as_ref()
            .is_some_and(|trial| self.steps_only_sampled_holds(trial))
    }

    /// [`Self::candidate_steps_only_sampled_holds`] for `trial`, open or just
    /// taken out for acceptance.
    fn steps_only_sampled_holds(&self, trial: &ActiveTrial) -> bool {
        if trial.scheduled_activation
            || self.analog.discontinuity_rising()
            || self.converted_output_changed()
            || trial.vectors.adc_moved.iter().any(|moved| *moved)
            || self.dac_level_moved(trial)
        {
            return false;
        }
        let mut sampled = false;
        for port in &self.event_ports {
            if port.direction
                == rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output
            {
                continue;
            }
            let moved = match port.bit {
                Some(bit) => {
                    let read = |digital: &MixedDigital| {
                        digital
                            .read(port.signal)
                            .map_or(FourStateBit::HighImpedance, |value| value.bit(bit))
                    };
                    read(&trial.rollback) != read(&self.state.digital)
                }
                None => {
                    trial.rollback.read_real(port.signal).map(f64::to_bits)
                        != self.state.digital.read_real(port.signal).map(f64::to_bits)
                }
            };
            if !moved {
                continue;
            }
            if !port.solution_sample {
                return false;
            }
            sampled = true;
        }
        sampled
    }

    /// Mark the real-valued ports whose event net a code model drives from the
    /// analog solution — `nodes` is every such net in the circuit — so their
    /// per-point samples are not reported as steps of the analog equations.
    /// See [`Self::candidate_discontinuity`].
    ///
    /// `solution_samples` is the subset only such a sample moves (see
    /// [`EventPort::solution_sample`]): a net whose every driver reads no
    /// event input, so nothing scheduled can move it.
    #[doc(hidden)]
    pub fn declare_analog_sampled_reals(
        &mut self,
        nodes: &std::collections::BTreeSet<usize>,
        solution_samples: &std::collections::BTreeSet<usize>,
    ) {
        let real_input = |port: &EventPort| {
            port.bit.is_none()
                && port.direction
                    != rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output
        };
        let sampled: Vec<DigitalSignalId> = self
            .event_ports
            .iter()
            .filter(|port| real_input(port) && nodes.contains(&port.node))
            .map(|port| port.signal)
            .collect();
        for input in &mut self.discrete_inputs {
            input.analog_sample = input.real && sampled.contains(&input.signal);
        }
        for port in &mut self.event_ports {
            port.solution_sample = real_input(port) && solution_samples.contains(&port.node);
        }
    }

    /// Whether the analog equations read a discrete value as it stands after
    /// the digital activity of a timepoint: a value an analog event body
    /// reads, or an edge an analog event waits on, whose slot reaches a
    /// contribution (`VerilogADevice::equations_read_variable`). The event
    /// pass sees the settled sample at the activation. Its contribution first
    /// acts on the outgoing step. Every other discrete read
    /// takes its left limit there ([`DiscreteAnalogInput::reads_left_limit`]),
    /// and an event body that only runs tasks steps nothing. A real that a
    /// code model samples off the analog solution is continuous at the
    /// timepoints and is not one.
    #[doc(hidden)]
    pub fn analog_reads_discrete_after_activity(&self) -> bool {
        self.discrete_inputs
            .iter()
            .any(|input| !input.reads_left_limit() && !input.analog_sample && input.feeds_equations)
    }

    /// Whether the analog block's `@(final_step)` body can change its
    /// equations (`VerilogADevice::final_step_feeds_equations`).
    #[doc(hidden)]
    pub fn analog_final_step_feeds_equations(&self) -> bool {
        self.analog.final_step_feeds_equations()
    }

    /// A converted output can jump, release its impedance, or start/retarget
    /// a ramp. Preserve both integration restart and endpoint feedback dating
    /// when the physical stamp moves from the host into a shared converter.
    fn converted_output_changed(&self) -> bool {
        let Some(trial) = &self.trial else {
            return false;
        };
        self.event_ports.iter().any(|port| {
            port.is_converted_output()
                && port.bit_in(&trial.rollback) != port.bit_in(&self.state.digital)
        })
    }

    /// Image the drives the activity due at this trial's own timepoint left,
    /// once per trial: see `TrialVectors::dac_after_endpoint`. Taken after
    /// that activity has run and before the trial publishes a crossing: by
    /// the circuit for every enrolled instance before any of them settles,
    /// and otherwise by the first settle pass.
    #[doc(hidden)]
    pub fn image_endpoint_activity(&mut self) -> Result<(), MixedSignalError> {
        let Some(trial) = self.trial.as_mut() else {
            return Ok(());
        };
        if trial.endpoint_imaged {
            return Ok(());
        }
        read_dac_bits(&self.state, &mut trial.vectors.dac_after_endpoint)?;
        trial.vectors.ports_after_endpoint.clear();
        trial.vectors.ports_after_endpoint.extend(
            self.event_ports
                .iter()
                .map(|port| port.bit_in(&self.state.digital)),
        );
        read_discrete_inputs(
            &self.state,
            &self.discrete_inputs,
            &mut trial.vectors.discrete_after_endpoint,
        );
        trial.endpoint_imaged = true;
        Ok(())
    }

    /// Whether the discrete half moved, inside this trial, something the
    /// analog equations read *over this trial's interval* — the question
    /// that decides whether an A/D crossing found on it is the circuit's own
    /// (`ActiveTrial::digital_feedback`).
    ///
    /// [`Self::digital_feedback_since_trial_start`] counts every movement since
    /// the trial opened. That over-counts one kind: a drive that acts from the
    /// first instant after the timepoint that moves it — a D/A bridge's bit, a
    /// converted output, a discrete read or a deferred digital event — moved by
    /// the activity due at the trial's own timepoint. The solution there holds
    /// the drive from before it (`stamp_dac_bridges`, `left_limit_image`, the
    /// shared converter's `dac_bridge_ramp_value`), so the step onto a clock
    /// edge solves exactly what it would have solved without the edge, and a
    /// threshold an unrelated input crosses inside it keeps its own instant.
    /// Those drives count only from the image taken after that activity:
    /// what moves them later in the trial is a process a crossing of this
    /// trial woke, which is the feedback the dating rule is for. The event
    /// pass sees settled flags and values, but its assignments cannot affect
    /// the incoming solve. Only continuous samples of the analog solution
    /// count from the trial's start.
    ///
    /// An operating point has no interval and no left limit; it answers as
    /// [`Self::digital_feedback_since_trial_start`] does.
    #[doc(hidden)]
    pub fn digital_feedback_into_interval(&self) -> Result<bool, MixedSignalError> {
        let Some(trial) = self.trial.as_ref() else {
            return Ok(false);
        };
        if trial.timestep_seconds <= 0.0 {
            return self.digital_feedback_since_trial_start();
        }
        let analog_sample_moved = self
            .discrete_inputs
            .iter()
            .zip(&trial.vectors.discrete_at_trial_start)
            .any(|(input, was)| {
                input.analog_sample
                    && read_discrete_input(&self.state, input).map(f64::to_bits)
                        != was.map(f64::to_bits)
            });
        if analog_sample_moved {
            return Ok(true);
        }
        if !trial.endpoint_imaged {
            return Ok(false);
        }
        if dac_bits_differ(&self.state, &trial.vectors.dac_after_endpoint)? {
            return Ok(true);
        }
        let converted_moved = self
            .event_ports
            .iter()
            .zip(&trial.vectors.ports_after_endpoint)
            .any(|(port, was)| {
                port.is_converted_output() && port.bit_in(&self.state.digital) != *was
            });
        if converted_moved {
            return Ok(true);
        }
        Ok(self
            .discrete_inputs
            .iter()
            .zip(&trial.vectors.discrete_after_endpoint)
            .any(|(input, was)| {
                !input.analog_sample
                    && read_discrete_input(&self.state, input).map(f64::to_bits)
                        != was.map(f64::to_bits)
            }))
    }

    #[doc(hidden)]
    pub fn analysis_step(&self) -> (bool, bool) {
        (
            self.analog_inputs.initial_step,
            self.analog_inputs.final_step,
        )
    }

    #[doc(hidden)]
    pub fn set_analysis_step(
        &mut self,
        initial: bool,
        final_step: bool,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("configure analysis step")?;
        if self.analysis_step() != (initial, final_step) {
            self.prepared_analog.invalidate();
            self.analog
                .make_mut()
                .try_set_analysis_step(initial, final_step)
                .map_err(analog_error)?;
            self.analog_inputs.initial_step = initial;
            self.analog_inputs.final_step = final_step;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn validate_analog_task_delivery(&self) -> Result<(), MixedSignalError> {
        if self.trial.is_some() {
            return Err(MixedSignalError::TrialProtocol {
                detail: "analog task delivery requires the mixed-signal trial to be accepted or rejected".into(),
            });
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn visit_accepted_analog_tasks(
        &mut self,
        consume: &mut dyn FnMut(rspice_veriloga_runtime::AnalogTaskEvent<'_>),
    ) -> Result<(), MixedSignalError> {
        self.validate_analog_task_delivery()?;
        // A read with no pending calls must not copy a shared rollback image.
        if self.analog.has_accepted_analog_tasks() {
            self.analog.make_mut().visit_accepted_analog_tasks(consume);
        }
        Ok(())
    }

    /// Physical module terminals, excluding the discrete port views.
    #[doc(hidden)]
    pub fn electrical_terminal_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.analog
            .terminal_names()
            .iter()
            .enumerate()
            .filter(|(_, name)| {
                !self
                    .state
                    .digital
                    .plan()
                    .signals
                    .iter()
                    .any(|signal| signal.name == **name)
            })
            .map(|(index, _)| self.analog.node_for_terminal(index))
    }

    /// Called only at fresh circuit elaboration after all connection validation.
    fn strip_event_boundaries(&mut self, nodes: &std::collections::BTreeSet<usize>) {
        let bridges = self.state.bridges.make_mut();
        self.event_nodes
            .extend(self.event_ports.iter().map(|port| port.node));
        self.event_nodes.extend(
            bridges
                .adc
                .iter()
                .filter(|bridge| !bridge.root_only && nodes.contains(&bridge.positive))
                .map(|bridge| bridge.positive),
        );
        self.event_nodes.extend(
            bridges
                .dac
                .iter()
                .filter(|bridge| nodes.contains(&bridge.positive))
                .map(|bridge| bridge.positive),
        );
        self.event_nodes.sort_unstable();
        self.event_nodes.dedup();
        bridges
            .adc
            .retain(|bridge| bridge.root_only || !nodes.contains(&bridge.positive));
        bridges
            .dac
            .retain(|bridge| !nodes.contains(&bridge.positive));
        self.state.accepted_adc_voltages = vec![0.0; bridges.adc.len()];
        self.state.accepted_adc_decisions = vec![None; bridges.adc.len()];
        self.state.accepted_adc_transition_times = vec![None; bridges.adc.len()];
        self.state.adc_history = vec![BoundaryNetHistory::default(); bridges.adc.len()];
        self.state.dac_history = vec![BoundaryNetHistory::default(); bridges.dac.len()];
        self.state.port_history = vec![BoundaryNetHistory::default(); self.event_ports.len()];
    }

    /// Every circuit node this module's matrix contributions can reach, in
    /// ascending order and without ground.
    ///
    /// The matrix topology builder needs this before the first stamp: a
    /// conductance has nowhere to land unless its `(row, col)` already exists
    /// in the sparsity pattern. Analog terminals couple through the module's
    /// own equations and D/A bridges couple their two nodes, so the union is
    /// what a conservative dense block must span — the same answer, and for the
    /// same reason, that `engine::matrix` computes for a `VerilogADevice`.
    #[doc(hidden)]
    pub fn coupled_nodes(&self) -> Vec<usize> {
        let mut nodes: Vec<usize> = analog_solver_nodes(&self.analog)
            .chain(
                self.state
                    .bridges
                    .dac
                    .iter()
                    .flat_map(|bridge| [bridge.positive, bridge.negative]),
            )
            .filter(|node| *node > 0 && self.event_nodes.binary_search(node).is_err())
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }

    /// The deck nodes this module drives through a D/A bridge, ground aside.
    ///
    /// Both endpoints of each bridge, because the pair is what it stamps: a
    /// bridge referenced to a named supply moves that node as hard as it moves
    /// its output.
    ///
    /// Two callers need exactly this set, for the same reason and on the same
    /// side of it as the XSPICE `dac_bridge`. Generic transient voltage LTE
    /// cannot judge these nodes: at a scheduled edge the bridge's source moves
    /// discontinuously, the predictor still carries the pre-edge slope, and the
    /// difference it reports is the edge itself rather than truncation error —
    /// no smaller step removes it, so the controller walks the step down to the
    /// solver floor chasing it. And a force-accepted point must not have the
    /// global voltage-delta limiter clip the same edge back toward the level it
    /// just left. `xspice::models::bridges` answers both questions this way for
    /// its own `out` port, and `xspice::XspiceInstance` publishes it through
    /// `transient_voltage_lte_excluded_nodes`; a mixed module's D/A output is
    /// the same object with the same step semantics.
    ///
    /// Only bridges that survived elaboration are here: a boundary that landed
    /// on a pure event net has no analog node to speak of and
    /// `strip_event_boundaries` has already removed it.
    #[doc(hidden)]
    pub fn dac_bridge_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.state
            .bridges
            .dac
            .iter()
            .flat_map(|bridge| [bridge.positive, bridge.negative])
            .filter(|node| *node > 0)
    }

    /// Whether one of this module's D/A bridges drives a deck net against node
    /// 0: its Thevenin branch has node 0 at one end. An A/D bridge only senses
    /// its net, and stamps nothing.
    #[doc(hidden)]
    pub fn drives_against_ground(&self) -> bool {
        self.state
            .bridges
            .dac
            .iter()
            .any(|bridge| bridge.positive == 0 || bridge.negative == 0)
    }

    /// Whether this module meets the analog solution other than through an
    /// event net a code model shares: an electrical terminal its analog block
    /// reads or drives, or an A/D or D/A bridge of its own, the input root of
    /// a converter that feeds it among them ([`Self::add_converter_input_root`]).
    #[doc(hidden)]
    pub fn meets_analog_solution(&self) -> bool {
        !self.state.bridges.adc.is_empty()
            || !self.state.bridges.dac.is_empty()
            || self.electrical_terminal_nodes().any(|node| node > 0)
    }

    /// The event nets this module drives: its output and inout event ports.
    #[doc(hidden)]
    pub fn driven_event_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.event_ports
            .iter()
            .filter(|port| {
                port.direction
                    != rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input
            })
            .map(|port| port.node)
    }

    /// One endpoint per discrete port, excluding ground. Root-only detectors
    /// are observations of a physical node, not additional event endpoints.
    /// Count the linked port once, independently of its conversion machinery.
    #[doc(hidden)]
    pub fn boundary_port_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.state
            .bridges
            .adc
            .iter()
            .filter(|bridge| !bridge.root_only)
            .map(|bridge| bridge.positive)
            .chain(self.state.bridges.dac.iter().map(|bridge| bridge.positive))
            .chain(self.event_ports.iter().map(|port| port.node))
            .filter(|node| *node > 0)
    }

    /// Verify direct ports after all electrical loads and event endpoints are
    /// known. A physical boundary must never be silently treated as an event net.
    #[doc(hidden)]
    pub fn validate_direct_event_ports(
        &self,
        nodes: &std::collections::BTreeSet<usize>,
    ) -> Result<(), MixedSignalError> {
        for port in &self.event_ports {
            if !nodes.contains(&port.node) {
                let signal = self.state.digital.plan().signal(port.signal).unwrap();
                return Err(MixedSignalError::InvalidBridge {
                    detail: format!(
                        "{} port '{}' requires an explicit electrical conversion at this boundary; direct event linking requires connected event endpoints without a continuous load",
                        if port.bit.is_none() {
                            "real-valued"
                        } else {
                            "bidirectional"
                        },
                        signal.name,
                    ),
                });
            }
        }
        Ok(())
    }

    /// The real-valued net a port that is not an input joins, as its
    /// declaration states it: the resolution its net type names, and whether
    /// this instance drives it — by a continuous assignment, or as a real
    /// variable output. `None` for an input, and for a four-state port.
    #[doc(hidden)]
    pub fn real_output_net(
        &self,
        port: &EventPort,
    ) -> Option<(
        rspice_veriloga::canonical_ir::digital::DigitalRealResolution,
        bool,
    )> {
        use rspice_veriloga::canonical_ir::digital::DigitalSignalKind;
        use rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection;
        if port.bit.is_some() || port.direction == DigitalLinkDirection::Input {
            return None;
        }
        let plan = self.state.digital.plan();
        let signal = plan.signal(port.signal)?;
        let DigitalSignalKind::Real(resolution) = signal.kind else {
            return None;
        };
        let drives = signal.procedurally_assignable
            || plan
                .drivers
                .iter()
                .any(|driver| driver.target.signal == port.signal);
        Some((resolution, drives))
    }

    /// The deck nodes this instance's real-valued ports that are not inputs
    /// reach, each with the port's name, its resolution and whether this
    /// instance drives it; one entry per node.
    #[doc(hidden)]
    pub fn real_output_ports(
        &self,
    ) -> Vec<(
        usize,
        &str,
        rspice_veriloga::canonical_ir::digital::DigitalRealResolution,
        bool,
    )> {
        let mut ports: Vec<_> = self
            .direct_event_ports()
            .filter_map(|(port, name)| {
                let (resolution, drives) = self.real_output_net(port)?;
                Some((port.node, name, resolution, drives))
            })
            .collect();
        // A driving port speaks for the node before one that only declares it.
        ports.sort_by_key(|&(node, _, _, drives)| (node, !drives));
        ports.dedup_by_key(|&mut (node, ..)| node);
        ports
    }

    #[doc(hidden)]
    pub fn direct_real_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.event_ports
            .iter()
            .filter(|port| port.bit.is_none())
            .map(|port| port.node)
    }

    /// Both a converted endpoint and the deck net it is traced under carry
    /// the four-state net's validity alongside its numeric history.
    pub(crate) fn four_state_real_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        use rspice_veriloga::canonical_ir::digital::DigitalRealResolution;
        let plan = self.digital_plan();
        self.event_ports
            .iter()
            .filter(move |port| {
                port.bit.is_none()
                    && plan
                        .signal(port.signal)
                        .and_then(|signal| signal.kind.resolution())
                        == Some(DigitalRealResolution::FourState)
            })
            .flat_map(|port| std::iter::once(port.node).chain(port.trace_node))
    }

    #[doc(hidden)]
    pub fn direct_event_ports(&self) -> impl Iterator<Item = (&EventPort, &str)> {
        self.event_ports.iter().map(|port| {
            (
                port,
                self.state
                    .digital
                    .plan()
                    .signal(port.signal)
                    .unwrap()
                    .name
                    .as_str(),
            )
        })
    }

    /// One event port as a message or a result names it: its port, and one
    /// bit of a bus by the index the module declares, `q[3]`.
    pub(crate) fn event_port_label(&self, port: &EventPort) -> String {
        match port.bit {
            Some(bit) => self.event_port_net_name(port, bit),
            None => self
                .state
                .digital
                .plan()
                .signal(port.signal)
                .map_or_else(String::new, |signal| signal.name.to_string()),
        }
    }

    /// Every signal some process, routine or continuous driver of the design
    /// writes, and every one a net alias joins to such a signal.
    pub(crate) fn assigned_signals(&self) -> std::collections::HashSet<DigitalSignalId> {
        let plan = self.state.digital.plan();
        let mut assigned: std::collections::HashSet<_> =
            plan.drivers.iter().map(|driver| driver.id.signal).collect();
        let bodies = plan
            .processes
            .iter()
            .map(|process| &process.function)
            .chain(plan.routines.iter().map(|routine| &routine.function));
        for body in bodies {
            assigned.extend(super::host::function_writes(body));
        }
        let mut joined: std::collections::HashMap<_, Vec<_>> = Default::default();
        for alias in &plan.bit_aliases {
            let (left, right) = (alias.left.signal, alias.right.signal);
            joined.entry(left).or_default().push(right);
            joined.entry(right).or_default().push(left);
        }
        let mut reached: Vec<_> = assigned.iter().copied().collect();
        while let Some(signal) = reached.pop() {
            for &other in joined.get(&signal).into_iter().flatten() {
                if assigned.insert(other) {
                    reached.push(other);
                }
            }
        }
        assigned
    }

    /// Whether `signal` is a variable, which an `initial` block can set.
    pub(crate) fn is_variable(&self, signal: DigitalSignalId) -> bool {
        self.state
            .digital
            .plan()
            .signal(signal)
            .is_some_and(|signal| signal.procedurally_assignable)
    }

    /// Move only the event endpoint when elaboration inserts an electrical
    /// converter. Continuous terminals retain their original solver nodes.
    #[doc(hidden)]
    pub fn rebind_event_port(&mut self, index: usize, node: usize) -> Result<(), MixedSignalError> {
        self.require_idle("rebind an event port")?;
        // Tied physical members need distinct port identities in a waveform
        // bus. Inspect the original aliases, which survive earlier rebindings.
        let tied_member = self.event_ports.get(index).is_some_and(|port| {
            port.trace_node.is_some()
                && self
                    .event_ports
                    .iter()
                    .filter(|other| {
                        other.signal == port.signal && other.trace_node == port.trace_node
                    })
                    .count()
                    > 1
        });
        let port =
            self.event_ports
                .get_mut(index)
                .ok_or_else(|| MixedSignalError::InvalidBridge {
                    detail: format!("event port index {index} is not declared"),
                })?;
        if let Some(bit) = port
            .bit
            .filter(|_| port.trace_node.is_none() || tied_member)
        {
            let signal = self.state.digital.plan().signal(port.signal).unwrap();
            let bus_name = format!("{}.{}", self.instance, signal.name);
            for bus in &mut self.boundary_buses {
                if bus.name == bus_name {
                    // Boundary members run from MSB to LSB for either range
                    // direction; `bit` is the packed value's bit position.
                    let member = bus.members.len() - 1 - bit as usize;
                    bus.members[member] = node;
                }
            }
        }
        port.node = node;
        Ok(())
    }

    #[doc(hidden)]
    pub fn declare_event_port(
        &mut self,
        signal: &str,
        bit: Option<u32>,
        node: usize,
        direction: rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("declare an event port")?;
        let id = self.state.digital.signal(signal)?;
        if let Some(bit) = bit {
            self.signal_bit(signal, bit)?;
        } else if !self.state.digital.is_real(id) {
            return Err(MixedSignalError::InvalidBridge {
                detail: format!("event port '{signal}' requires a real-valued signal"),
            });
        }
        self.event_ports.push(EventPort {
            signal: id,
            bit,
            node,
            direction,
            trace_node: (direction
                != rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Inout)
                .then_some(node),
            solution_sample: false,
            converter: None,
        });
        Ok(())
    }

    /// Name what this module's boundary crosses, for a boundary diagnostic:
    /// the deck converter on each converted port's private endpoint, from
    /// `converter`, and each boundary node's deck name, from `net`.
    #[doc(hidden)]
    pub fn name_boundary_crossings(
        &mut self,
        converter: impl Fn(usize) -> Option<String>,
        net: impl Fn(usize) -> Option<String>,
    ) {
        for port in &mut self.event_ports {
            if port.converted_bit().is_some() {
                port.converter = converter(port.node).map(std::sync::Arc::from);
            }
        }
        let mut names = std::collections::BTreeMap::new();
        self.boundary_trace_bindings(|node, _, _, _| {
            if let Some(name) = net(node) {
                names.insert(node, name);
            }
        });
        self.boundary_net_names = std::sync::Arc::new(names);
    }

    /// Signal names and electrical endpoints of the built-in boundaries.
    /// Wiring is available before digital startup, so circuit elaboration can
    /// validate it against event ports declared by later instances.
    #[doc(hidden)]
    pub fn boundary_connections(&self) -> impl Iterator<Item = (&str, usize)> + '_ {
        self.state
            .bridges
            .adc
            .iter()
            .filter(|bridge| !bridge.root_only)
            .flat_map(|bridge| {
                [
                    (bridge.signal_name.as_str(), bridge.positive),
                    (bridge.signal_name.as_str(), bridge.negative),
                ]
            })
            .chain(self.state.bridges.dac.iter().flat_map(|bridge| {
                [
                    (bridge.signal_name.as_str(), bridge.positive),
                    (bridge.signal_name.as_str(), bridge.negative),
                ]
            }))
            .chain(self.event_ports.iter().map(|port| {
                (
                    self.state
                        .digital
                        .plan()
                        .signal(port.signal)
                        .unwrap()
                        .name
                        .as_str(),
                    port.node,
                )
            }))
    }

    /// Every boundary net's committed four-state value, paired with the circuit
    /// node the deck attached it to and with which half of the boundary it came
    /// from.
    ///
    /// Both bridge directions are reported, and the direction is reported with
    /// them: an A/D bridge's signal is what the module *read* off that node and
    /// a D/A bridge's is what it *drove* onto it. Those are different claims
    /// about the same net and they disagree for as long as the analog node
    /// takes to cross the reader's threshold, so a caller that has to name one
    /// value for the net needs to know which is which. Speculative state is
    /// never reported — this reads the accepted store, and every trial that has
    /// not been accepted has already been rolled back.
    #[doc(hidden)]
    pub fn boundary_digital_values<F>(&self, mut sink: F)
    where
        F: FnMut(usize, FourStateBit, BoundaryBitSource),
    {
        self.boundary_trace_bindings(|node, signal, bit, source| {
            if let Some(value) = self.state.digital.read(signal) {
                sink(node, value.bit(bit), source);
            }
        });
    }

    /// Each deck net a converted port bit was moved off, with the event
    /// endpoint the bit sits on now.
    pub(crate) fn traced_port_endpoints(&self, mut sink: impl FnMut(usize, usize)) {
        for port in &self.event_ports {
            if let (Some(deck), Some(_)) = (port.trace_node, port.bit)
                && deck != port.node
                && deck > 0
            {
                sink(deck, port.node);
            }
        }
    }

    #[doc(hidden)]
    pub fn boundary_trace_bindings(
        &self,
        mut sink: impl FnMut(usize, DigitalSignalId, u32, BoundaryBitSource),
    ) {
        for port in &self.event_ports {
            if let (Some(node), Some(bit)) = (port.trace_node, port.bit) {
                let source = match port.direction {
                    rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input => {
                        BoundaryBitSource::Sampled
                    }
                    _ => BoundaryBitSource::Driven,
                };
                sink(node, port.signal, bit, source);
            }
        }
        for bridge in self
            .state
            .bridges
            .adc
            .iter()
            .filter(|bridge| !bridge.root_only)
        {
            sink(
                bridge.positive,
                bridge.driven_signal(),
                bridge.bit,
                BoundaryBitSource::Sampled,
            );
        }
        for bridge in &self.state.bridges.dac {
            sink(
                bridge.positive,
                bridge.signal,
                bridge.bit,
                BoundaryBitSource::Driven,
            );
        }
    }

    /// The deck net of each real port elaboration moved onto a converter's
    /// private endpoint, with that endpoint and whether the module drove or
    /// read the net there: the real counterpart of
    /// [`Self::boundary_trace_bindings`], so a real boundary records its
    /// value under the author's net name as a digital one does. The value is
    /// the endpoint's event net, which holds the port's value from the first
    /// instant.
    #[doc(hidden)]
    pub fn real_boundary_trace_bindings(
        &self,
        mut sink: impl FnMut(usize, usize, BoundaryBitSource),
    ) {
        for port in self.event_ports.iter().filter(|port| port.bit.is_none()) {
            let Some(deck) = port
                .trace_node
                .filter(|deck| *deck != port.node && *deck > 0)
            else {
                continue;
            };
            let source = match port.direction {
                rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input => {
                    BoundaryBitSource::Sampled
                }
                _ => BoundaryBitSource::Driven,
            };
            sink(deck, port.node, source);
        }
    }

    /// The deck net of the converted port bit on event node `endpoint`, and
    /// the processes that write it, each as `xs.initial#0 (initial)`: what a
    /// failure after an edge there names, since the endpoint is
    /// elaboration's private copy of the bit. The instance alone stands for
    /// the writer when no process writes the port signal directly.
    #[doc(hidden)]
    pub fn converted_bit_origin(&self, endpoint: usize) -> Option<(usize, Vec<String>)> {
        let port = self.event_ports.iter().find(|port| port.node == endpoint)?;
        let (_, deck) = port.converted_bit()?;
        let mut writers: Vec<String> = self
            .state
            .digital
            .plan()
            .processes
            .iter()
            .filter(|process| super::host::process_writes(process).contains(&port.signal))
            .map(|process| self.process_name(process))
            .collect();
        if writers.is_empty() {
            writers.push(self.instance.clone());
        }
        Some((deck, writers))
    }

    /// A process of this module as a diagnostic names it,
    /// `xs.initial#0 (initial)`.
    fn process_name(
        &self,
        process: &rspice_veriloga::canonical_ir::digital::CfgDigitalProcess,
    ) -> String {
        let label = super::host::process_label(process, usize::from(process.id));
        format!("{}.{label}", self.instance)
    }

    /// Every process of this module a change of `signal` wakes, named.
    fn waking(&self, signal: Option<DigitalSignalId>) -> Vec<String> {
        let Some(signal) = signal else {
            return Vec::new();
        };
        self.state
            .digital
            .plan()
            .processes
            .iter()
            .filter(|process| super::host::process_reads(process).contains(&signal))
            .map(|process| self.process_name(process))
            .collect()
    }

    /// The event endpoints of this module's converted port bits, each with
    /// its deck net: the node elaboration moved the bit to, whose value
    /// [`Self::boundary_trace_bindings`] also records on the deck net.
    #[doc(hidden)]
    pub fn converter_event_endpoints(&self, mut sink: impl FnMut(usize, usize)) {
        for port in &self.event_ports {
            if let Some((_, deck)) = port.converted_bit() {
                sink(deck, port.node);
            }
        }
    }

    /// Every bus this module's vector boundary ports declare over deck nodes.
    ///
    /// Empty for a module with no vector discrete port, which is what makes a
    /// scalar-only deck publish the same empty bus table it always did.
    #[doc(hidden)]
    pub fn boundary_buses(&self) -> &[BoundaryBus] {
        &self.boundary_buses
    }

    /// Record that one vector boundary port's bits are one word.
    ///
    /// A declaration, like a bridge: taken while the module is being wired and
    /// never during a trial, which is why it is refused on a running host
    /// rather than merged into one.
    #[doc(hidden)]
    pub fn declare_boundary_bus(&mut self, bus: BoundaryBus) -> Result<(), MixedSignalError> {
        self.require_idle("declare a boundary bus")?;
        self.boundary_buses.push(bus);
        Ok(())
    }

    /// Add an analog-to-digital bridge with hysteresis onto one bit of
    /// `signal`.
    ///
    /// `bit` is `0` for a scalar net and the bit's own position for one
    /// conductor of a vector. `nodes` is the `(positive, negative)` circuit-node
    /// pair the boundary is sampled across, where `0` is ground — one argument
    /// because it is one differential net, which is how every reader of the
    /// bridge tables treats it.
    pub fn add_adc_bridge(
        &mut self,
        signal: &str,
        bit: u32,
        nodes: (usize, usize),
        low_threshold: f64,
        high_threshold: f64,
    ) -> Result<(), MixedSignalError> {
        let (positive, negative) = nodes;
        self.require_idle("add a bridge")?;
        if !low_threshold.is_finite()
            || !high_threshold.is_finite()
            || low_threshold > high_threshold
        {
            return Err(MixedSignalError::InvalidBridge {
                detail: "A/D thresholds must be finite and low <= high".into(),
            });
        }
        let (id, width) = self.signal_bit(signal, bit)?;
        let range = self.state.digital.declared_range(id);
        self.max_circuit_node = self.max_circuit_node.max(positive).max(negative);
        self.state.bridges.make_mut().adc.push(AdcBridge {
            signal: Some(id),
            bit,
            signal_name: boundary_net_name(signal, bit, width, range),
            positive,
            negative,
            low: low_threshold,
            high: high_threshold,
            root_only: false,
            threshold_behavior: crate::xspice::AnalogThresholdBehavior::Hysteresis,
            converter_input: None,
            converter_threshold: 0,
            decides_by_located: false,
            quiet: crate::xspice::ThresholdQuiet::default(),
        });
        self.state.accepted_adc_voltages.push(0.0);
        self.state.accepted_adc_decisions.push(None);
        self.state.accepted_adc_transition_times.push(None);
        self.state.adc_history.push(BoundaryNetHistory::default());
        Ok(())
    }

    /// Bind a root detector to the input actually sampled by a converter.
    /// The host owns its trial history; no HDL bit or output driver is required.
    #[doc(hidden)]
    pub fn add_converter_input_root(
        &mut self,
        instance: usize,
        instance_name: &str,
        threshold: &crate::xspice::AnalogInputThreshold,
        decides_by_located: bool,
    ) -> Result<(), MixedSignalError> {
        self.require_idle("add a converter root")?;
        if !threshold.low.is_finite()
            || !threshold.high.is_finite()
            || threshold.low > threshold.high
        {
            return Err(MixedSignalError::InvalidBridge {
                detail: "A/D thresholds must be finite and low <= high".into(),
            });
        }
        let input = (instance, threshold.port.clone(), threshold.element);
        let ordinal = self
            .state
            .bridges
            .adc
            .iter()
            .filter(|bridge| bridge.converter_input.as_ref() == Some(&input))
            .count();
        // A second threshold on one element is a second net crossing, and is
        // named apart; the first keeps the name every existing image hashes.
        let suffix = if ordinal == 0 {
            String::new()
        } else {
            format!("#{ordinal}")
        };
        self.state.bridges.make_mut().adc.push(AdcBridge {
            signal: None,
            bit: 0,
            signal_name: format!(
                "{instance_name}.{}[{}]{suffix}",
                threshold.port, threshold.element
            ),
            positive: 0,
            negative: 0,
            low: threshold.low,
            high: threshold.high,
            root_only: true,
            threshold_behavior: threshold.behavior,
            converter_input: Some(input),
            converter_threshold: ordinal,
            decides_by_located,
            quiet: threshold.quiet,
        });
        self.state.accepted_adc_voltages.push(0.0);
        self.state.accepted_adc_decisions.push(None);
        self.state.accepted_adc_transition_times.push(None);
        self.state.adc_history.push(BoundaryNetHistory::default());
        Ok(())
    }

    /// Hand every converter whose root's located crossing decided this
    /// candidate that crossing, and take it back from every other, before
    /// the converters are evaluated here; see
    /// [`crate::xspice::LocatedCrossing`].
    #[doc(hidden)]
    pub fn hand_located_crossings(
        &self,
        mut hand: impl FnMut(usize, &str, usize, usize, Option<crate::xspice::LocatedCrossing>),
    ) {
        let Some(trial) = self.trial.as_ref() else {
            return;
        };
        for (index, bridge) in self.state.bridges.adc.iter().enumerate() {
            if !bridge.decides_by_located {
                continue;
            }
            if let Some((instance, port, element)) = &bridge.converter_input {
                let located = self
                    .scratch
                    .ledger
                    .decided(index, trial.time_seconds)
                    .map(HeldCrossing::located);
                hand(
                    *instance,
                    port,
                    *element,
                    bridge.converter_threshold,
                    located,
                );
            }
        }
    }

    /// Copy current converter inputs after Active input refresh, before any
    /// converter publishes. Samples belong to this trial and disappear on rollback.
    #[doc(hidden)]
    pub fn sample_converter_inputs(
        &mut self,
        mut sample: impl FnMut(usize, &str, usize, usize) -> Option<f64>,
    ) -> Result<(), MixedSignalError> {
        let Some(trial) = self.trial.as_mut() else {
            return Ok(());
        };
        for (index, bridge) in self.state.bridges.adc.iter().enumerate() {
            if let Some((instance, port, element)) = &bridge.converter_input {
                let value = sample(*instance, port, *element, bridge.converter_threshold)
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: format!(
                            "converter input '{}' has no finite analog sample",
                            bridge.signal_name
                        ),
                    })?;
                trial.vectors.converter_samples[index] = Some(value);
            }
        }
        Ok(())
    }

    /// Add a digital-to-analog Thevenin bridge driven by one bit of `signal`.
    ///
    /// `bit` and `nodes` are read exactly as [`Self::add_adc_bridge`] reads
    /// them.
    pub fn add_dac_bridge(
        &mut self,
        signal: &str,
        bit: u32,
        nodes: (usize, usize),
        low_level: f64,
        high_level: f64,
        output_resistance: f64,
    ) -> Result<(), MixedSignalError> {
        let (positive, negative) = nodes;
        self.require_idle("add a bridge")?;
        if !low_level.is_finite()
            || !high_level.is_finite()
            || !output_resistance.is_finite()
            || output_resistance <= 0.0
        {
            return Err(MixedSignalError::InvalidBridge {
                detail:
                    "D/A levels must be finite and output resistance must be finite and positive"
                        .into(),
            });
        }
        let (id, width) = self.signal_bit(signal, bit)?;
        let range = self.state.digital.declared_range(id);
        self.max_circuit_node = self.max_circuit_node.max(positive).max(negative);
        self.state.bridges.make_mut().dac.push(DacBridge {
            signal: id,
            bit,
            signal_name: boundary_net_name(signal, bit, width, range),
            positive,
            negative,
            low: low_level,
            high: high_level,
            resistance: output_resistance,
        });
        self.state.dac_history.push(BoundaryNetHistory::default());
        Ok(())
    }

    /// Earliest exact event time the analog stepper must use as a breakpoint.
    ///
    /// A tick's seconds, not a floored analog time: this is the value D5
    /// clause 2 asks the step controller to stop bit-exactly at, and the tick
    /// is where the event actually is.
    pub fn next_event_time(&self) -> Result<Option<f64>, MixedSignalError> {
        if let Some(standalone) = &self.standalone {
            return standalone.next_event_time();
        }
        self.state
            .digital
            .next_tick()
            .map(|tick| {
                self.resolution
                    .ticks_to_seconds(tick)
                    .map_err(DigitalRunError::from)
            })
            .transpose()
            .map_err(Into::into)
    }

    /// Start a rollbackable analog trial and deliver the exact digital slot at
    /// this timestamp before the first Newton stamp.
    ///
    /// `time_seconds` is the analog timepoint, wherever the step controller
    /// put it. It is floored onto the tick grid to name the digital slot, and
    /// kept unquantized for everything answered in seconds.
    pub fn begin_trial(
        &mut self,
        time_seconds: f64,
        timestep_seconds: f64,
        integration: IntegrationCoefficients,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), MixedSignalError> {
        self.begin_trial_with_integration_rules(
            time_seconds,
            timestep_seconds,
            integration,
            integration,
            initial_step,
            final_step,
            false,
        )
    }

    /// Start a trial that is guaranteed never to be committed.
    ///
    /// The solver's rollbackable probe. `stamp_xspice_transient_trial` is the
    /// same shape one layer out: evaluate, stamp, restore, decide nothing. A
    /// probe is what lets a Newton iteration see this module's continuous
    /// equations and its D/A levels without the boundary having been decided,
    /// and what lets a residual be assembled at a timepoint that is not a
    /// candidate endpoint at all, such as an LTE probe.
    ///
    /// The static residual a Xyce OneStep step keeps is not a probe. It is
    /// read by [`Self::stamp_static_dae`] from the settled acceptance trial
    /// before that trial prepares and commits, so its D/A levels are the
    /// trial's left limit, the levels the step into the timepoint was solved
    /// with.
    ///
    /// The one difference from [`Self::begin_trial`] is the monotonicity check.
    /// That check exists because acceptance advances the analog integrator, so
    /// a second acceptance at one instant would advance it twice; a probe never
    /// reaches that path — [`Self::accept_trial`] refuses one by name — so the
    /// check has nothing to protect and would refuse legitimate assemblies.
    /// Every other guard, the missed-breakpoint one included, still applies.
    #[cfg(test)]
    pub(crate) fn begin_probe_trial(
        &mut self,
        time_seconds: f64,
        timestep_seconds: f64,
        integration: IntegrationCoefficients,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), MixedSignalError> {
        self.begin_trial_with_integration_rules(
            time_seconds,
            timestep_seconds,
            integration,
            integration,
            initial_step,
            final_step,
            true,
        )
    }

    /// Declare the default `absdelta` expression tolerance (see
    /// [`MixedDigitalCoordinator::set_absdelta_expression_tolerance`]) for the
    /// wheel this module runs on its own.
    #[doc(hidden)]
    pub fn set_absdelta_expression_tolerance(&mut self, tolerance: f64) {
        self.absdelta_expression_tolerance = tolerance;
        if let Some(standalone) = self.standalone.as_mut() {
            standalone.set_absdelta_expression_tolerance(tolerance);
        }
    }

    /// Declare the smallest interval the analog solver may advance by.
    ///
    /// Zero — the default, and what a host driven directly rather than by the
    /// transient stepper keeps — means no solver has declared one, and every
    /// activation stepped past is treated as a lost breakpoint. A positive
    /// floor is the stepper's hard minimum timestep.
    #[doc(hidden)]
    pub fn set_analog_step_floor(&mut self, floor: f64) {
        self.analog_step_floor = if floor.is_finite() && floor > 0.0 {
            floor
        } else {
            0.0
        };
    }

    /// The published copy of the circuit's one floor this module measures a
    /// stepped-past activation against.
    #[doc(hidden)]
    pub fn analog_step_floor(&self) -> f64 {
        self.analog_step_floor
    }

    /// The last accepted analog time, or zero before the first acceptance.
    fn accepted_analog_time(&self) -> f64 {
        if self.state.started {
            self.state.accepted_time
        } else {
            0.0
        }
    }

    /// Begin a circuit trial with separate derivative and internal-state rules.
    /// A probe may inspect an already accepted timepoint but cannot commit.
    ///
    /// # Contract for a schedule finer than the analog resolution
    ///
    /// The digital scheduler owns the exact time and the ordering of every
    /// activation; the analog solver owes an activation only a timepoint at or
    /// after it. A trial past a pending activation is therefore opened rather
    /// than refused whenever that activation is closer to the accepted analog
    /// time than [`Self::set_analog_step_floor`]'s interval — no analog time
    /// exists between the two, so the activation is drained with the rest of
    /// the queue at this trial's tick, in tick order, and every activation in
    /// that window coalesces onto one analog timepoint. A `` `timescale
    /// 1ps/1fs `` clock, a sub-picosecond `#delay` chained onto an A/D
    /// crossing, and two activations inside one breakpoint tolerance all land
    /// this way. [`MixedSignalError::MissedDigitalBreakpoint`] is kept for an
    /// activation the stepper had a legal interval to and skipped anyway.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn begin_trial_with_integration_rules(
        &mut self,
        time_seconds: f64,
        timestep_seconds: f64,
        integration: IntegrationCoefficients,
        state_integration: IntegrationCoefficients,
        initial_step: bool,
        final_step: bool,
        probe: bool,
    ) -> Result<(), MixedSignalError> {
        self.solved_step_kept = false;
        if !self.digital_started {
            return Err(MixedSignalError::TrialProtocol {
                detail: "digital execution must start before a mixed trial".into(),
            });
        }
        self.require_idle("begin a trial")?;
        if !timestep_seconds.is_finite() || timestep_seconds < 0.0 {
            return Err(MixedSignalError::TrialProtocol {
                detail: "timestep must be finite and nonnegative".into(),
            });
        }
        // Reject the complete configuration before timestep setup can promote
        // an operating-point candidate or invalidate any retained state.
        integration.validate().map_err(analog_error)?;
        state_integration.validate().map_err(analog_error)?;
        if integration.active != state_integration.active {
            return Err(MixedSignalError::TrialProtocol {
                detail: "derivative and state integration rules must share the active analysis"
                    .into(),
            });
        }
        let tick = hdl_tick(time_seconds, |at| at.floor_tick(self.resolution))?;
        // Monotonicity is enforced on the analog time, not on the tick. Many
        // trials share one tick once the step controller is in charge, and all
        // of them are legitimate; what is not legitimate is repeating or
        // preceding a timepoint already accepted, because `accept_trial`
        // advances the analog integrator and a second acceptance at the same
        // instant would advance it twice.
        if !probe && self.state.started && time_seconds <= self.state.accepted_time {
            return Err(MixedSignalError::TrialProtocol {
                detail: format!(
                    "trial time {time_seconds:e} s does not advance past the accepted mixed-module \
                     time {:e} s; a repeated timepoint would advance the integrator twice",
                    self.state.accepted_time
                ),
            });
        }
        // Before anything below drains the queue: see
        // `ActiveTrial::scheduled_activation`.
        let scheduled_activation = self
            .state
            .digital
            .next_tick()
            .is_some_and(|next| next <= tick);
        if let Some(next) = self.state.digital.next_tick()
            && next < tick
        {
            let scheduled_seconds = self
                .resolution
                .ticks_to_seconds(next)
                .map_err(DigitalRunError::from)?;
            // An activation the stepper had a legal interval to and stepped
            // over is a lost breakpoint. One closer to the accepted analog
            // time than the solver's hard minimum is not reachable at all, so
            // it is landed on this timepoint instead of ending the run: the
            // queue below drains to this trial's tick in tick order, which is
            // where the activation keeps its exact time and its ordering.
            // A trial at the activation's own seconds has landed on it, even
            // where those seconds are a later tick's too and floor to it.
            let floor = self.analog_step_floor();
            if scheduled_seconds < time_seconds
                && (!floor.is_finite()
                    || floor <= 0.0
                    || scheduled_seconds - self.accepted_analog_time() >= floor)
            {
                return Err(MixedSignalError::MissedDigitalBreakpoint {
                    scheduled_seconds,
                    trial_seconds: time_seconds,
                });
            }
        }

        // Taken before anything in this function can run the discrete half,
        // so the settle pass can tell a boundary this trial moved from one
        // that was already where it is. Both halves of the digital-to-analog
        // path are imaged, because either one changes the continuous problem
        // inside the step and the dating rule cannot tell them apart.
        read_dac_bits(&self.state, &mut self.scratch.trial.dac_at_trial_start)?;
        read_discrete_inputs(
            &self.state,
            &self.discrete_inputs,
            &mut self.scratch.trial.discrete_at_trial_start,
        );
        self.prepare_analog_event_trial()?;
        // Read before anything in this trial can sample the inputs again: the
        // device still holds what the accepted point read.
        let input_step_origin = (timestep_seconds > 0.0 && self.accepted_point_stepped_a_read())
            .then(|| self.accepted_analog_time());
        let rollback = self.state.digital.clone();
        let previous_inputs = self.analog_inputs;
        self.analog
            .capture_evaluation_state(&mut self.scratch.trial.analog_evaluation);
        let inputs = AnalogSolverInputs {
            analysis: 2,
            phase: self.analog_inputs.phase,
            initial_step,
            final_step,
            time_seconds,
            timestep_seconds,
            integration,
            state_integration,
        };
        // A due process can read V(...). Defer its activation until stamp or
        // bridge settling supplies this trial's candidate analog solution.
        // Each Newton probe starts from `rollback`, so the process is replayed
        // against the current candidate instead of retaining an earlier read.
        let prepare = self.apply_analog_inputs(inputs).and_then(|()| {
            // A digital-only activation has no analog read to defer. Preserve
            // its immediate begin-trial behavior without copying an idle host.
            if self.analog_probes.is_empty()
                && self
                    .state
                    .digital
                    .next_tick()
                    .is_some_and(|next| next <= tick)
            {
                self.state.digital.make_mut().advance_to(tick)?;
            }
            Ok(())
        });
        if let Err(error) = prepare {
            self.state.digital = rollback;
            // These are inputs this device was holding a moment ago, so
            // putting them back cannot be refused for being invalid; and if
            // the device has become unusable, the refusal worth reporting is
            // the one that made it so rather than a consequence of it.
            let _ = self.apply_analog_inputs(previous_inputs);
            let _ = self
                .analog
                .make_mut()
                .restore_evaluation_state(&self.scratch.trial.analog_evaluation);
            return Err(error);
        }
        self.analog_inputs = inputs;
        self.analog
            .make_mut()
            .set_transition_input_step_origin(input_step_origin);
        let start_digital =
            time_seconds == 0.0 && !self.state.started && self.state.initial_digital.is_some();
        if start_digital {
            self.state.digital = self.state.initial_digital.as_ref().unwrap().clone();
        }
        // Refilled rather than allocated. `clone_from` and `resize` keep the
        // allocation the last trial handed back, and every one of these is the
        // same length on every trial of a run, so an opened trial allocates
        // nothing.
        let mut vectors = std::mem::take(&mut self.scratch.trial);
        vectors.discrete_inputs.clear();
        vectors
            .discrete_inputs
            .extend(self.discrete_inputs.iter().map(|input| {
                [input.variable, input.validity].map(|slot| {
                    self.analog
                        .discrete_state_value(slot)
                        .expect("canonical discrete input is a state variable")
                })
            }));
        vectors
            .transition_times
            .clone_from(&self.state.accepted_adc_transition_times);
        vectors
            .sampled_adc_voltages
            .clone_from(&self.state.accepted_adc_voltages);
        vectors
            .adc_decisions
            .clone_from(&self.state.accepted_adc_decisions);
        vectors.converter_samples.clear();
        vectors
            .converter_samples
            .resize(self.state.bridges.adc.len(), None);
        vectors
            .probe_values
            .clone_from(&self.state.accepted_probe_values);
        vectors.adc_moved.clear();
        vectors
            .adc_moved
            .resize(self.state.bridges.adc.len(), false);
        vectors.dac_moved.clear();
        vectors
            .dac_moved
            .resize(self.state.bridges.dac.len(), false);
        self.trial = Some(ActiveTrial {
            observation_refinement: None,
            start_digital,
            digital_feedback: false,
            endpoint_imaged: false,
            analog_step: false,
            scheduled_activation,
            rollback,
            analog_inputs: previous_inputs,
            tick,
            published_tick: tick,
            time_seconds,
            timestep_seconds,
            probe,
            bridge_iterations: 0,
            bridges_quiet: false,
            vectors,
        });
        if let Some(mut standalone) = self.standalone.take() {
            let opened = standalone.begin(self);
            self.standalone = Some(standalone);
            if let Err(error) = opened {
                let trial = self.trial.take().expect("just opened host trial");
                self.unwind(trial);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Whether a trial is open.
    #[doc(hidden)]
    pub fn trial_active(&self) -> bool {
        self.trial.is_some()
    }

    /// Record that some enrolled instance's discrete half moved something an
    /// analog block reads inside this trial.
    ///
    /// One instance's D/A bridge and another's A/D bridge can sit on one deck
    /// node, and one instance's discrete variable steers the current its own
    /// analog block pushes into a node any other instance may sense, so what
    /// moved need not belong to the instance whose crossing is being dated.
    /// The coordinator makes the comparison for every enrolled instance at
    /// once and reports the disjunction here.
    #[doc(hidden)]
    pub fn note_shared_digital_feedback(&mut self) {
        if let Some(trial) = self.trial.as_mut() {
            trial.digital_feedback = true;
        }
    }

    /// Record that the circuit's shared process queue had an activation of its
    /// own due at or before this trial's tick when the trial opened.
    ///
    /// An enrolled instance holds values, not a queue, so it cannot read this
    /// for itself; the coordinator owns the wheel every enrolled instance
    /// schedules into and reports its answer here. The fact is the circuit's
    /// rather than this instance's on purpose: one instance's clock and
    /// another's D/A bridge can meet on one deck node, so the question a
    /// boundary move has to be judged against is whether *anything* was
    /// scheduled to run at this timepoint. See
    /// [`ActiveTrial::scheduled_activation`].
    #[doc(hidden)]
    pub fn note_scheduled_activation(&mut self) {
        if let Some(trial) = self.trial.as_mut() {
            trial.scheduled_activation = true;
        }
    }

    /// Record that the analog solution stepped over this trial's interval:
    /// an ideal switch of the circuit changed state at the candidate. An
    /// instance cannot see the circuit's switches, so the circuit reports it.
    /// See [`ActiveTrial::analog_step`].
    #[doc(hidden)]
    pub fn note_analog_step(&mut self) {
        if let Some(trial) = self.trial.as_mut() {
            trial.analog_step = true;
        }
    }

    /// Whether the discrete half has moved anything this instance's analog
    /// equations read since the open trial began — a D/A bridge's bit, or a
    /// discrete variable an analog block references.
    ///
    /// Both halves are asked of the *store*, against the image of it taken
    /// before anything in the trial could run the discrete half, so what is
    /// answered is "did the digital world move this, inside this interval". A
    /// variable the analog half writes and the discrete half only reads never
    /// answers yes here, because the analog half does not write the store.
    ///
    /// Answers nothing when no trial is open: with no trial there is no
    /// interval for anything to have moved inside.
    pub(crate) fn digital_feedback_since_trial_start(&self) -> Result<bool, MixedSignalError> {
        let Some(trial) = self.trial.as_ref() else {
            return Ok(false);
        };
        if self.converted_output_changed()
            || dac_bits_differ(&self.state, &trial.vectors.dac_at_trial_start)?
        {
            return Ok(true);
        }
        Ok(discrete_reads_differ(
            &self.state,
            &self.discrete_inputs,
            &trial.vectors.discrete_at_trial_start,
        ))
    }

    fn advance_trial_digital(&mut self, circuit_voltages: &[f64]) -> Result<(), MixedSignalError> {
        if let Some(mut standalone) = self.standalone.take() {
            let advanced = standalone.advance(self, circuit_voltages);
            self.standalone = Some(standalone);
            return advanced;
        }
        let tick = self.active_tick()?;
        let start = self.trial.as_ref().is_some_and(|trial| trial.start_digital);
        if start
            || self
                .state
                .digital
                .next_tick()
                .is_some_and(|next| next <= tick)
        {
            fill_analog_probes(
                &self.analog_probes,
                circuit_voltages,
                &mut self.scratch.probes,
            );
            let probes = std::mem::take(&mut self.scratch.probes);
            let advanced =
                self.advance_digital_at_candidate(circuit_voltages, &probes, tick, start);
            self.scratch.probes = probes;
            advanced?;
        }
        Ok(())
    }

    fn sample_discrete_inputs(&mut self) -> Result<bool, MixedSignalError> {
        let mut changed = false;
        let left = left_limit_image(self.trial.as_ref());
        for input in &self.discrete_inputs {
            let sampled = match left {
                Some(left) if input.reads_left_limit() => read_discrete_value(left, input),
                _ => read_discrete_input(&self.state, input),
            };
            changed |= input.sample(self.analog.make_mut(), sampled)?;
        }
        Ok(changed)
    }

    /// Push one set of solver inputs into the analog device.
    ///
    /// The one writer of those five, so a trial and a trial's undo cannot
    /// drift apart in what they consider the device's inputs to be. The two
    /// analysis setters return without touching anything when the value they
    /// are handed is the value the device already holds, which is what makes
    /// the undo path cost a handful of comparisons.
    fn apply_analog_inputs(&mut self, inputs: AnalogSolverInputs) -> Result<(), MixedSignalError> {
        self.prepared_analog.invalidate();
        let analog = self.analog.make_mut();
        analog
            .try_set_analysis_type(inputs.analysis)
            .map_err(analog_error)?;
        analog
            .try_set_analysis_phase(inputs.phase)
            .map_err(analog_error)?;
        analog
            .try_set_analysis_step(inputs.initial_step, inputs.final_step)
            .map_err(analog_error)?;
        analog
            .try_set_time(inputs.time_seconds)
            .map_err(analog_error)?;
        analog
            .try_set_timestep(inputs.timestep_seconds)
            .map_err(analog_error)?;
        analog
            .try_set_integration_rules(inputs.integration, inputs.state_integration)
            .map_err(analog_error)?;
        Ok(())
    }

    /// Put the analog device's solver inputs back to where a trial found them.
    fn undo_analog_inputs(&mut self, inputs: AnalogSolverInputs) -> Result<(), MixedSignalError> {
        self.apply_analog_inputs(inputs)?;
        self.analog_inputs = inputs;
        Ok(())
    }

    /// Apply co-timed external digital input drives during the active trial.
    /// An interpolated observer host queues each bank at the candidate endpoint,
    /// so earlier observations cannot see a future external input.
    #[cfg(test)]
    pub fn force_digital(&mut self, drives: &[(&str, &str)]) -> Result<(), MixedSignalError> {
        if self.state.digital.is_view() && self.standalone.is_none() {
            return Err(MixedSignalError::TrialProtocol {
                detail:
                    "circuit-owned digital inputs must be driven through the circuit coordinator"
                        .into(),
            });
        }
        let tick = self.active_tick()?;
        let mut parsed = Vec::with_capacity(drives.len());
        for &(name, spelling) in drives {
            let signal = self.state.digital.signal(name)?;
            let value = super::parse_four_state(spelling).ok_or_else(|| {
                MixedSignalError::InvalidBridge {
                    detail: format!("`{spelling}` is not a four-state value for `{name}`"),
                }
            })?;
            parsed.push((signal, value));
        }
        if let Some(standalone) = &mut self.standalone {
            standalone.queue_forces(&parsed)?;
            self.trial.as_mut().expect("validated trial").bridges_quiet = false;
            return Ok(());
        }
        let probes = self
            .trial
            .as_ref()
            .map(|trial| trial.vectors.probe_values.clone())
            .unwrap_or_default();
        let digital = self.state.digital.make_mut();
        digital.sample_analog_probes(&probes);
        if self
            .analog_probes
            .iter()
            .any(|probe| matches!(probe, AnalogProbeWiring::Variable { .. }))
        {
            let MixedDigital::Owned(digital) = digital else {
                unreachable!("view refused above")
            };
            digital.prepare_forces(&parsed, tick)?;
        } else {
            digital.force_many(&parsed, tick)?;
        }
        // A drive published into the slot can move a D/A input, so the
        // boundary is no longer known quiet.
        if let Some(trial) = self.trial.as_mut() {
            trial.bridges_quiet = false;
        }
        Ok(())
    }

    /// Stamp both the module's continuous equations and every active D/A
    /// bridge at a point the solver has already settled on.
    ///
    /// The accepted-point evaluation, the candidate inspection and the
    /// module's own tests all take this entry: whatever the analog half
    /// refuses here, there is no iterate left to throw away, so the refusal is
    /// the run's. [`Self::stamp_trial`] is the Newton-loop entry.
    pub fn stamp<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let pass = &mut SolutionPass::default();
        self.stamp_in(circuit_voltages, pass, matrix_add, rhs_add)
    }

    /// [`Self::stamp`] as one instance of a pass over every instance.
    #[doc(hidden)]
    pub fn stamp_in<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let classify = analog_accepted_error;
        self.stamp_classified(circuit_voltages, pass, matrix_add, rhs_add, classify)
    }

    /// The same stamp at a Newton TRIAL point, where a non-finite analog value
    /// is a property of the candidate rather than of the module.
    ///
    /// One entry per answer instead of one entry and a classification: the
    /// wording a mixed host's failure carries — "at a trial iterate" — is a
    /// claim about which loop asked, and only the caller knows that.
    #[doc(hidden)]
    pub fn stamp_trial<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let pass = &mut SolutionPass::default();
        self.stamp_trial_in(circuit_voltages, pass, matrix_add, rhs_add)
    }

    /// [`Self::stamp_trial`] as one instance of a pass over every instance.
    #[doc(hidden)]
    pub fn stamp_trial_in<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let classify = analog_trial_error;
        self.stamp_classified(circuit_voltages, pass, matrix_add, rhs_add, classify)
    }

    /// See [`VerilogADevice::forget_solved_charges`].
    pub(crate) fn forget_solved_charges(&mut self) {
        self.analog.make_mut().forget_solved_charges();
    }

    /// See [`VerilogADevice::hold_solved_charges`].
    pub(crate) fn hold_solved_charges(&mut self) {
        self.analog.make_mut().hold_solved_charges();
    }

    /// See [`VerilogADevice::settle_solved_charges`].
    pub(crate) fn settle_solved_charges(&mut self) {
        self.analog.make_mut().settle_solved_charges();
    }

    fn stamp_classified<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
        mut matrix_add: M,
        mut rhs_add: R,
        classify: AnalogRefusal,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        self.active_tick()?;
        self.validate_solution(circuit_voltages, pass)?;
        self.advance_trial_digital(circuit_voltages)?;
        if self.meets_no_equation() {
            return Ok(());
        }
        self.sample_discrete_inputs()?;
        if self
            .analog_probes
            .iter()
            .any(|probe| matches!(probe, AnalogProbeWiring::Variable { .. }))
        {
            self.prepared_analog.prepare(
                self.analog.make_mut(),
                &self.discrete_inputs,
                circuit_voltages,
                classify,
            )?;
            self.prepared_analog.stamp(&mut matrix_add, &mut rhs_add);
        } else {
            self.analog
                .make_mut()
                .try_stamp(circuit_voltages, &mut matrix_add, &mut rhs_add)
                .map_err(|error| classify(&error))?;
        }
        self.stamp_dac_bridges(&mut matrix_add, &mut rhs_add)
    }

    /// Observe the already settled candidate without running HDL, resampling
    /// A/D inputs, or changing the analog operator/task state.
    #[doc(hidden)]
    pub fn stamp_static_dae<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let pass = &mut SolutionPass::default();
        self.stamp_static_dae_in(circuit_voltages, pass, matrix_add, rhs_add)
    }

    /// [`Self::stamp_static_dae`] as one instance of a pass over every
    /// instance.
    #[doc(hidden)]
    pub fn stamp_static_dae_in<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
        mut matrix_add: M,
        mut rhs_add: R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        self.active_tick()?;
        self.validate_solution(circuit_voltages, pass)?;
        if !self.trial.as_ref().is_some_and(|trial| trial.bridges_quiet) {
            return Err(MixedSignalError::TrialProtocol {
                detail: "static history requires a settled mixed boundary".into(),
            });
        }
        if self.meets_no_equation() {
            return Ok(());
        }
        self.analog
            .make_mut()
            .try_stamp_with_mode(
                circuit_voltages,
                &mut matrix_add,
                &mut rhs_add,
                rspice_veriloga::vm::VerilogAEvaluationMode::StaticDaeProbe,
            )
            .map_err(analog_error)?;
        self.stamp_dac_bridges(&mut matrix_add, &mut rhs_add)
    }

    pub(crate) fn stamp_dac_bridges<M, R>(
        &self,
        matrix_add: &mut M,
        rhs_add: &mut R,
    ) -> Result<(), MixedSignalError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        // The left limit, as every digital-to-analog path drives it (see
        // `xspice::models::bridges`'s `dac_bridge_ramp_value`): a bit this
        // trial's own activations moved changes the drive from the first
        // instant after the trial's timepoint, so the solution AT it is solved
        // with the bit the trial opened with. The move is still reported, by
        // `candidate_discontinuity`, so the step leaving this timepoint restarts
        // integration from it. An operating point has no "before" to hold: it
        // is solved at the settled state, which is what its zero interval says.
        let digital = match &self.trial {
            Some(trial) if trial.timestep_seconds > 0.0 => &trial.rollback,
            _ => &self.state.digital,
        };
        for bridge in &self.state.bridges.dac {
            let value =
                digital
                    .read(bridge.signal)
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: format!("D/A signal `{}` disappeared", bridge.signal_name),
                    })?;
            let Some(level) = bridge.driven_level(value.bit(bridge.bit)) else {
                continue;
            };
            let conductance = 1.0 / bridge.resistance;
            // Ground has no matrix row, so a bridge referred to it stamps only
            // its live side. Stamping row `0` for it would land on whichever
            // node occupies the first row — including, for a module whose own
            // first terminal is there, its own equation.
            let positive = matrix_row(bridge.positive);
            let negative = matrix_row(bridge.negative);
            if let Some(row) = positive {
                matrix_add(row, row, conductance);
                rhs_add(row, conductance * level);
            }
            if let Some(row) = negative {
                matrix_add(row, row, conductance);
                rhs_add(row, -conductance * level);
            }
            if let (Some(positive), Some(negative)) = (positive, negative) {
                matrix_add(positive, negative, -conductance);
                matrix_add(negative, positive, -conductance);
            }
        }
        Ok(())
    }

    /// Ask the transient controller to solve at the earliest A/D crossing this
    /// settled trial published inside its own interval.
    ///
    /// Read from the trial rather than predicted before it, because the fact
    /// that decides whether a crossing is an interior root at all — did the
    /// discrete half move something the analog equations read in this interval
    /// — is one the discrete half has to run to establish.
    /// [`Self::settle_into`] has already applied that fact when it dated each
    /// transition: a crossing on an interval such a movement happened in is
    /// dated at the endpoint, so it is not interior here and asks for nothing.
    /// The two rules are therefore one rule, written once — the fourth
    /// question of this module's "three time bases". The movement it is applied
    /// from may have happened in a Newton probe this trial never saw, which is
    /// what [`CandidateLedger`] exists to carry; without it the landing this
    /// refinement has just reached is rejected in favour of an instant behind
    /// itself, and the controller bisects into the root it had already found,
    /// one accepted timepoint per rung, down to `minimum_timestep`.
    ///
    /// The window below is [`endpoint_root_window`], which is the one place it
    /// is derived.
    ///
    /// # An interval that opens on a drive step
    ///
    /// A D/A drive the accepted point stepped acts from the first instant after
    /// it, so the analog solution leaves that point from a right limit no
    /// accepted sample holds — [`Self::accepted_point_stepped_a_drive`]. A
    /// crossing on such an interval is interpolated from the left limit, and
    /// the chord then puts a crossing the step caused at its first instant
    /// somewhere inside the interval; refining towards it re-solves a shorter
    /// interval whose chord does the same, halving towards the accepted point
    /// one rejected solve at a time until the floor stops it. So the first
    /// question asked of such a crossing is the one that separates the two
    /// cases: land one minimum step past the accepted point. A crossing the
    /// step caused is already there and is the endpoint's own; one the circuit
    /// causes later is not, and the next interval interpolates it from a sample
    /// that is the right limit. Whether any drive in the circuit stepped at the
    /// accepted point is supplied by the caller, `opened_on_drive_step`: one
    /// instance's D/A bridge and another's A/D bridge can share a deck node, so
    /// the circuit asks for every instance at once.
    #[doc(hidden)]
    pub fn boundary_refinement_time(
        &self,
        minimum_timestep: f64,
        opened_on_drive_step: bool,
    ) -> Result<Option<f64>, MixedSignalError> {
        let Some(trial) = self.trial.as_ref() else {
            return Ok(None);
        };
        if !self.state.started || trial.time_seconds <= self.state.accepted_time {
            return Ok(None);
        }
        if !minimum_timestep.is_finite() || minimum_timestep <= 0.0 {
            return Err(MixedSignalError::TrialProtocol { detail: "boundary root refinement requires the solver's positive finite minimum timestep".into() });
        }
        let time = trial.time_seconds;
        let start = self.state.accepted_time;
        let tolerance = endpoint_root_window(time, start, minimum_timestep);
        let first_allowed = first_landing_after(start, minimum_timestep);
        let mut earliest = trial.observation_refinement.and_then(|event| {
            let target = event.max(first_allowed);
            (target < time && time - target > tolerance).then_some(target)
        });
        for (index, (moved, crossing)) in trial
            .vectors
            .adc_moved
            .iter()
            .zip(&trial.vectors.transition_times)
            .enumerate()
        {
            // A bridge that did not move this trial keeps the accepted
            // transition time it was opened with, which is not this interval's.
            if !*moved {
                continue;
            }
            let Some(crossing) = *crossing else {
                continue;
            };
            if time - crossing <= tolerance {
                continue;
            }
            // A converter root's crossing that already decided this
            // candidate needs no landing; see `settle_analog_bridges`.
            if self.scratch.ledger.decided(index, time).is_some() {
                continue;
            }
            // Land past the root by half its resolution, as the analog cross
            // operator does; see `root_landing`. Never quantize this physical
            // solve to HDL ticks.
            let target = if opened_on_drive_step {
                first_allowed
            } else {
                root_landing(crossing, start, first_allowed)
            };
            if target >= time {
                continue;
            }
            earliest = Some(earliest.map_or(target, |current| current.min(target)));
        }
        Ok(earliest)
    }

    /// Sample all A/D bridges from one converged candidate, publish each
    /// transition at its own instant in ascending crossing order, and settle
    /// every same-time delta cycle. Returns true when digital activity changed
    /// any D/A input and Newton must be repeated at the same timestamp.
    ///
    /// Each transition is dated by interpolating its threshold crossing inside
    /// the trial's step, by the same rule the Xyce DIG code models date theirs
    /// — [`threshold_crossing_time`]. That instant is kept unquantized in the
    /// accepted state, it is what every process the transition wakes reads as
    /// `$abstime`, and the digital slot it is published into is the tick
    /// *nearest* it, because Verilog-AMS LRM 2.4 section 7.3.6.1 places an
    /// analog event in the digital domain at the nearest digital time tick.
    ///
    /// Two bridges that crossed at two instants are two events. They are
    /// published one after the other, earliest first, each at its own tick —
    /// not as one bank at the latest of their ticks, which would delay the
    /// earlier one by a whole tick and report its `$abstime` as the later
    /// one's.
    ///
    /// Nearest here and floored in [`Self::begin_trial`] are not a
    /// contradiction, because they quantize two different quantities — see
    /// this module's "three time bases". That one floors *the trial's*
    /// timestamp to bound how far the digital world may be advanced. This one
    /// rounds *the transition's* timestamp to name the tick its event belongs
    /// to, and the standard fixes that at the nearest tick.
    ///
    /// The `max` is what keeps the rounding one-directional. A crossing in the
    /// lower half of the trial's tick rounds to the tick before it, which is a
    /// slot the digital world has already left, so the clamp publishes it here
    /// instead; a crossing in the upper half rounds to the tick after, which is
    /// still ahead and is left alone. The mark it is clamped against belongs to
    /// the *trial*, not to this pass (`ActiveTrial::published_tick`), because a
    /// later Newton iteration of the same trial can interpolate a root behind
    /// one already published. Nothing is queued between the crossing and here
    /// to reorder against, because [`Self::begin_trial`] has already refused a
    /// step that passed a scheduled event.
    ///
    /// Only the crossing's zero-delay consequences execute at this physical
    /// time. Its reporting tick — nearest to the crossing, then clamped
    /// forward, which is this lane's quantization and not the ceiling the
    /// other event kernel's wakes take — does not authorize draining unrelated
    /// timers; those remain pending until analog time reaches their timestamp.
    pub fn settle_analog_bridges(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<bool, MixedSignalError> {
        self.settle_analog_bridges_with_abort(circuit_voltages, &crate::abort_signal::NoAbort)
    }

    /// [`Self::settle_analog_bridges`] as one instance of a pass over every
    /// instance.
    #[doc(hidden)]
    pub fn settle_analog_bridges_in(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
    ) -> Result<bool, MixedSignalError> {
        let abort = &crate::abort_signal::NoAbort;
        self.settle_analog_bridges_with_abort_in(circuit_voltages, pass, abort)
    }

    /// Settle a candidate with cooperative cancellation during interpolated
    /// observer execution. On refusal, reject the still-open trial before retry.
    pub fn settle_analog_bridges_with_abort(
        &mut self,
        circuit_voltages: &[f64],
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<bool, MixedSignalError> {
        let pass = &mut SolutionPass::default();
        self.settle_analog_bridges_with_abort_in(circuit_voltages, pass, abort)
    }

    fn settle_analog_bridges_with_abort_in(
        &mut self,
        circuit_voltages: &[f64],
        pass: &mut SolutionPass,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<bool, MixedSignalError> {
        if let Some(mut standalone) = self.standalone.take() {
            let settled = standalone.settle(self, circuit_voltages, abort);
            self.standalone = Some(standalone);
            return settled;
        }
        let tick = self.active_tick()?;
        let (time_seconds, timestep_seconds, iterations) = {
            let trial = self
                .trial
                .as_mut()
                .expect("active_tick validated the trial");
            trial.bridge_iterations = trial.bridge_iterations.saturating_add(1);
            (
                trial.time_seconds,
                trial.timestep_seconds,
                trial.bridge_iterations,
            )
        };
        if iterations > self.max_bridge_iterations {
            return Err(MixedSignalError::BridgeIterationLimit {
                tick,
                limit: self.max_bridge_iterations,
            });
        }
        self.validate_solution(circuit_voltages, pass)?;
        // Borrowed for the whole pass, so the bridge tables and the store can
        // be read while the working vectors are written. Handed back at every
        // exit — the `?`s below give up their allocations rather than their
        // correctness, and each of those refusals ends the run.
        let mut scratch = std::mem::take(&mut self.scratch);
        let settled = self.settle_into(
            &mut scratch,
            tick,
            time_seconds,
            timestep_seconds,
            circuit_voltages,
        );
        self.scratch = scratch;
        settled
    }

    /// [`Self::settle_analog_bridges`]'s body, with the scratch vectors held
    /// apart from the host so both can be borrowed at once.
    fn settle_into(
        &mut self,
        scratch: &mut TrialScratch,
        tick: u64,
        time_seconds: f64,
        timestep_seconds: f64,
        circuit_voltages: &[f64],
    ) -> Result<bool, MixedSignalError> {
        read_dac_bits(&self.state, &mut scratch.dac_before)?;
        fill_analog_probes(&self.analog_probes, circuit_voltages, &mut scratch.probes);
        let start = self.trial.as_ref().is_some_and(|trial| trial.start_digital);
        if start
            || self
                .state
                .digital
                .next_tick()
                .is_some_and(|next| next <= tick)
        {
            self.advance_digital_at_candidate(circuit_voltages, &scratch.probes, tick, start)?;
        }
        // The first pass has now run the activity due at this timepoint and
        // has published nothing yet: what that activity left is the image a
        // left-limited drive is measured from.
        self.image_endpoint_activity()?;
        // Established after the discrete half has run and before the first
        // crossing of this pass is dated: whether the digital world moved
        // something the analog equations read over this interval is what
        // decides how to date one, and the trial's own `dac_moved` and the
        // device's own copy of the discrete reads are not written until the
        // end of the pass.
        if self.digital_feedback_into_interval()?
            && let Some(trial) = self.trial.as_mut()
        {
            trial.digital_feedback = true;
        }
        let digital_feedback = self
            .trial
            .as_ref()
            .is_some_and(|trial| trial.digital_feedback);
        let analog_step = self.trial.as_ref().is_some_and(|trial| trial.analog_step);
        // Latched the first time this candidate is seen to have been fed back
        // into, because the trial that sees it is not the trial the effect is
        // dated in: the solver rolls this one back and solves the moved problem
        // in the next Newton probe. [`CandidateLedger`] carries the argument in
        // full.
        if digital_feedback && let Some(trial) = self.trial.as_ref() {
            scratch.ledger.arm(time_seconds, &trial.vectors.adc_moved);
        }
        scratch.bit_drives.clear();
        scratch.drives.clear();
        scratch.crossings.clear();
        scratch.endpoint_dated.clear();
        scratch.sampled.clear();
        for (index, bridge) in self.state.bridges.adc.iter().enumerate() {
            let voltage = if bridge.converter_input.is_some() {
                self.trial
                    .as_ref()
                    .and_then(|trial| trial.vectors.converter_samples[index])
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: format!(
                            "converter input '{}' was not sampled in this trial",
                            bridge.signal_name
                        ),
                    })?
            } else {
                node_voltage(circuit_voltages, bridge.positive)
                    - node_voltage(circuit_voltages, bridge.negative)
            };
            scratch.sampled.push(voltage);
            let held = if bridge.root_only {
                self.trial
                    .as_ref()
                    .and_then(|trial| trial.vectors.adc_decisions[index])
            } else {
                self.state
                    .digital
                    .read(bridge.driven_signal())
                    .map(|value| value.bit(bridge.bit))
            };
            let previous = self
                .state
                .started
                .then_some(self.state.accepted_adc_voltages[index]);
            // On or past a crossing this candidate's root located, a sample
            // that has crossed is decided by the crossing, and the event is
            // dated there rather than at the landing. See
            // `crate::xspice::LocatedCrossing`.
            if bridge.decides_by_located
                && let Some(located) = scratch.ledger.located_at(index, time_seconds)
            {
                let start = self.state.accepted_time;
                let decides = located.decides(
                    time_seconds,
                    start,
                    self.state.accepted_adc_voltages[index],
                    voltage,
                    endpoint_root_window(time_seconds, start, self.analog_step_floor),
                );
                scratch
                    .ledger
                    .mark_decided(index, decides.then_some(time_seconds));
                if decides {
                    let bit = located.bit;
                    if held != Some(bit)
                        && let Some(trial) = self.trial.as_mut()
                    {
                        trial.vectors.adc_decisions[index] = Some(bit);
                        trial.vectors.transition_times[index] = Some(located.time);
                        trial.vectors.adc_moved[index] = true;
                    }
                    continue;
                }
            }
            let Some((bit, threshold)) = bridge.decision(voltage, previous, held) else {
                continue;
            };
            // Compared as a bit rather than by building the value the bridge
            // would publish: a bridge carries one bit, and a `FourStateValue`
            // is two heap planes, so building one to discover the boundary has
            // not moved was an allocation for the common answer.
            if held == Some(bit) {
                continue;
            }
            // A step the digital half moved the analog equations in stepped
            // this node itself, at the tick that movement happened on, so
            // there is no interior root to interpolate towards: the transition
            // is this endpoint's own.
            //
            // Asked of this bridge rather than of the trial, because the
            // movement may have happened in a Newton probe the solver has
            // already rolled back, and because a bridge that published before
            // it crossed on the circuit's own account and keeps its instant.
            //
            // The endpoint is also the only instant for a crossing that
            // leaves a threshold the accepted sample sat on exactly by no more
            // than floating-point resolution: see `crossing_below_resolution`,
            // and for one across an ideal switch's change of state, which
            // steps the analog solution at the endpoint itself: see
            // `ActiveTrial::analog_step`.
            let carried = digital_feedback
                || analog_step
                || scratch.ledger.carries(time_seconds, index)
                || (self.state.started
                    && crossing_below_resolution(
                        self.state.accepted_adc_voltages[index],
                        voltage,
                        threshold,
                    ));
            let crossing = if carried {
                time_seconds
            } else {
                threshold_crossing_time(
                    time_seconds,
                    time_seconds - timestep_seconds,
                    timestep_seconds,
                    self.state.accepted_adc_voltages[index],
                    voltage,
                    threshold,
                )
            };
            if bridge.root_only {
                // Kept across the rollback that lands the root, for the
                // landing to decide by; see `CandidateLedger`. Only a
                // crossing the root will land on is kept: one inside the
                // interval by more than the root's window. What it decides is
                // the state just past the threshold crossed, which is not
                // `bit` where one step crossed both edges of a band.
                let start = self.state.accepted_time;
                let rising = voltage > self.state.accepted_adc_voltages[index];
                let past = if rising {
                    threshold.next_up()
                } else {
                    threshold.next_down()
                };
                let first_landing = first_landing_after(start, self.analog_step_floor);
                if bridge.decides_by_located
                    && !carried
                    && time_seconds - crossing
                        > endpoint_root_window(time_seconds, start, self.analog_step_floor)
                    && let Some((past, _)) = bridge.decision(past, previous, held)
                    && held != Some(past)
                {
                    // A crossing before the first instant the root may land
                    // on, at the accepted point itself or within a solver
                    // floor of it, has no interior to land in: the root would
                    // take a floor step only to date it where it is dated
                    // now. It decides this candidate instead, when nothing
                    // it causes the converter to do comes before the
                    // candidate: its edge's delay, or for an entry into the
                    // band the timeout before the X. A ramp whose accepted
                    // point fell exactly on a band edge took a floor step at
                    // each entry.
                    let quiet = if past == FourStateBit::Unknown {
                        bridge.quiet.band
                    } else {
                        bridge.quiet.edge
                    };
                    let decided_here = crossing < first_landing && time_seconds - start <= quiet;
                    scratch.ledger.locate(
                        index,
                        HeldCrossing {
                            time: crossing,
                            bit: past,
                            threshold,
                            direction: if rising { 1.0 } else { -1.0 },
                            landing: if decided_here {
                                time_seconds
                            } else {
                                root_landing(crossing, start, first_landing)
                            },
                            decided_at: decided_here.then_some(time_seconds),
                        },
                    );
                }
                if let Some(trial) = self.trial.as_mut() {
                    trial.vectors.adc_decisions[index] = Some(bit);
                    trial.vectors.transition_times[index] = Some(crossing);
                    trial.vectors.adc_moved[index] = true;
                }
                continue;
            }
            scratch.bit_drives.push((index, bit));
            scratch.crossings.push((index, crossing));
            scratch.endpoint_dated.push(carried);
        }
        // Each transition carries its own instant, so the pass publishes in
        // ascending crossing order rather than as one bank: two bridges that
        // crossed at different times are two events, and collapsing them onto
        // the later one's tick delays the earlier one by a whole tick.
        order_publications_by_crossing(
            &mut scratch.bit_drives,
            &mut scratch.crossings,
            &mut scratch.endpoint_dated,
        );
        // Sampled from the same converged candidate the bridges were, and
        // published into the store *before* the transitions that wake the
        // processes reading it. That ordering is what makes the standard's own
        // sampler exact: `always @(posedge clk) x = V(in);` wakes in the delta
        // cycle this publish opens, and reads the analog solution the edge it
        // woke on was itself detected in — Verilog-AMS LRM 2.4 section
        // 7.3.6.3's "analog value calculated for the time corresponding to a
        // real promotion of the digital time", with the two domains at one
        // timepoint and nothing to interpolate between.
        fill_analog_probes(&self.analog_probes, circuit_voltages, &mut scratch.probes);
        // Carried by the trial rather than seeded here, so the running maximum
        // spans every Newton iteration of it — see `ActiveTrial::published_tick`.
        let mut published_tick = self
            .trial
            .as_ref()
            .map_or(tick, |trial| trial.published_tick);
        let mut group = 0;
        while group < scratch.crossings.len() {
            let crossing = scratch.crossings[group].1;
            let end = scratch.crossings[group..]
                .iter()
                .position(|(_, other)| *other != crossing)
                .map_or(scratch.crossings.len(), |offset| group + offset);
            // One drive per signal, not per bridge. A vector boundary port is
            // N bridges over one discrete signal, and the store publishes a
            // whole signal at a time (`store.rs`'s `force` refuses a value
            // that is not the declared width), so the bits that moved at this
            // instant are composed onto the value the signal holds now and the
            // port publishes as one transition — which is what the discrete
            // half's own vector assignment is. Bits whose bridge is inside its
            // threshold window, or crossed at another instant, keep what they
            // hold until their own publication.
            compose_bit_drives(
                &self.state,
                &scratch.bit_drives[group..end],
                &mut scratch.drives,
            )?;
            // Verilog-AMS LRM 2.4 section 7.3.6.1: an analog event crossing
            // into the digital domain lands on the *nearest* digital time
            // tick. This is the transition's own timestamp being quantized,
            // which is not the mapping `begin_trial` applies to the trial's
            // timestamp — see this module's "three time bases".
            //
            // An endpoint-dated transition is exempt, and must be: rounding
            // the trial's own timestamp would publish into the tick *after*
            // the one the trial is running, which is the digital world being
            // run past an instant the integrator has accepted. The trial's
            // floored tick is where this transition belongs, because the
            // event that caused it happened on that tick.
            //
            // The exemption is read from the bridges of this group rather than
            // from the trial: one pass can hold an endpoint-dated crossing and
            // an interpolated one at once, and only the former names no tick of
            // its own. A group is one instant, so all it takes is that the
            // instant be the endpoint's — which is what an endpoint-dated
            // bridge in it says.
            //
            // `published_tick` carries the running maximum rather than the
            // group's own answer, which is what keeps the sequence monotone: a
            // crossing in the lower half of a tick rounds to a slot the
            // digital world has already left, and an earlier group — of this
            // pass or of an earlier Newton iteration of this same trial — may
            // have left a later one still.
            let crossing_tick = if scratch.endpoint_dated[group..end]
                .iter()
                .any(|dated| *dated)
            {
                tick
            } else {
                hdl_tick(crossing, |at| at.nearest_tick(self.resolution))?
            };
            published_tick = published_tick.max(crossing_tick);
            if let Some(trial) = self.trial.as_mut() {
                trial.published_tick = published_tick;
            }
            if !scratch.drives.is_empty() {
                if self.state.digital.is_view() {
                    self.state.digital.make_mut().force_many_from_analog_at(
                        &scratch.drives,
                        published_tick,
                        crossing,
                        time_seconds,
                    )?;
                } else {
                    self.with_analog_participant(circuit_voltages, |digital, producer| {
                        digital.sample_analog_probes(&scratch.probes);
                        digital.force_many_from_analog_at(
                            &scratch.drives,
                            published_tick,
                            crossing,
                            time_seconds,
                            producer,
                        )
                    })?;
                }
                if let Some(trial) = self.trial.as_mut() {
                    for &(index, _) in &scratch.bit_drives[group..end] {
                        trial.vectors.transition_times[index] = Some(crossing);
                        trial.vectors.adc_moved[index] = true;
                    }
                }
            }
            group = end;
        }
        let events_published = self.publish_local_analog_events(circuit_voltages)?;
        read_dac_bits(&self.state, &mut scratch.dac_after)?;
        // Circuit-owned processes see the complete A/D bank before any analog
        // equation reads their outputs. The group samples these inputs at stamp.
        let inputs_changed = !self.state.digital.is_view() && self.sample_discrete_inputs()?;
        let changed = events_published || inputs_changed || scratch.dac_before != scratch.dac_after;
        if let Some(trial) = self.trial.as_mut() {
            // Which D/A nets moved, not merely that one did. The boundary
            // diagnostic names participants, and a `!=` on the whole vector
            // knows only that the set moved.
            for (index, (was, now)) in scratch
                .dac_before
                .iter()
                .zip(&scratch.dac_after)
                .enumerate()
            {
                if was != now {
                    trial.vectors.dac_moved[index] = true;
                }
            }
            trial.bridges_quiet = !changed;
            std::mem::swap(
                &mut trial.vectors.sampled_adc_voltages,
                &mut scratch.sampled,
            );
            std::mem::swap(&mut trial.vectors.probe_values, &mut scratch.probes);
        }
        Ok(changed)
    }

    /// Commit both domains atomically after bridges and Newton are quiet.
    ///
    /// The quiet is a precondition, and it is enforced: a trial whose last
    /// [`Self::settle_analog_bridges`] reported that a D/A input moved still
    /// owes the solver a Newton pass at this timestamp, and one that never
    /// sampled its bridges has an unexamined boundary. Committing either would
    /// advance the analog integrator over a boundary state the analog solution
    /// was never solved against.
    pub fn accept_trial(&mut self) -> Result<(), MixedSignalError> {
        let trial = self.prepare_trial_acceptance()?;
        self.apply_prepared_acceptance(trial);
        Ok(())
    }

    /// Reserve a validated candidate for the circuit's acceptance barrier.
    /// Dropping the reservation restores this host; committing cannot fail.
    #[doc(hidden)]
    pub fn prepare_circuit_acceptance(
        &mut self,
    ) -> Result<PreparedMixedAcceptance<'_>, (String, MixedSignalError)> {
        match self.prepare_trial_acceptance() {
            Ok(trial) => Ok(PreparedMixedAcceptance {
                host: self,
                trial: Some(trial),
            }),
            Err(error) => {
                if let Some(trial) = self.trial.take() {
                    self.unwind(trial);
                }
                Err((self.instance_name().to_string(), error))
            }
        }
    }

    fn prepare_trial_acceptance(&mut self) -> Result<ActiveTrial, MixedSignalError> {
        let trial = self
            .trial
            .as_ref()
            .ok_or_else(|| MixedSignalError::TrialProtocol {
                detail: "there is no active trial to accept".into(),
            })?;
        if trial.probe {
            return Err(MixedSignalError::TrialProtocol {
                detail: "a probe trial cannot be accepted; probes exist so a residual can be \
                         assembled at a timepoint the solver is not committing"
                    .into(),
            });
        }
        if trial.observation_refinement.is_some() {
            return Err(MixedSignalError::TrialProtocol {
                detail: "an interpolated event changed analog inputs inside this trial; solve at its refinement boundary before accepting".into(),
            });
        }
        if !trial.bridges_quiet {
            return Err(MixedSignalError::TrialProtocol {
                detail: "settle_analog_bridges must report the boundary quiet before a trial is \
                         accepted; sample the bridges, and repeat Newton while they keep moving"
                    .into(),
            });
        }
        let mut validate = || {
            if self.analog.delay_may_read_discrete()
                && let Some(left) = left_limit_image(Some(trial))
            {
                let inputs = self
                    .discrete_inputs
                    .iter()
                    .filter(|input| input.reads_left_limit());
                if inputs.clone().any(|input| {
                    read_discrete_value(left, input).map(f64::to_bits)
                        != read_discrete_input(&self.state, input).map(f64::to_bits)
                }) {
                    let samples = inputs.flat_map(|input| {
                        let lanes =
                            DiscreteAnalogInput::lanes(read_discrete_input(&self.state, input));
                        [input.variable, input.validity].into_iter().zip(lanes)
                    });
                    self.analog.make_mut().stage_discrete_delay_steps(samples)?;
                }
            }
            self.analog.validate_advance_state()
        };
        if let Err(error) = validate() {
            let trial = self.trial.take().expect("checked above");
            self.unwind(trial);
            return Err(analog_error(error));
        }
        let trial = self.trial.take().expect("checked above");
        // Fold this timepoint into each boundary net's accepted history before
        // anything is committed, so a boundary that has been moving at every
        // accepted timepoint is refused with the analog integrator still where
        // the trial found it. Folded into the scratch pair rather than a fresh
        // one, so the refusal that never fires costs no allocation.
        let mut histories = BoundaryHistories {
            adc: std::mem::take(&mut self.scratch.adc_history),
            dac: std::mem::take(&mut self.scratch.dac_history),
            ports: std::mem::take(&mut self.scratch.port_history),
        };
        self.fold_boundary_histories(&trial, &mut histories);
        let oscillation = self.boundary_flip_run(&histories, trial.tick);
        self.scratch.adc_history = histories.adc;
        self.scratch.dac_history = histories.dac;
        self.scratch.port_history = histories.ports;
        if let Some(oscillation) = oscillation {
            self.unwind(trial);
            return Err(oscillation);
        }
        Ok(trial)
    }

    /// Called only with the candidate returned by prepare_trial_acceptance,
    /// while a reservation excludes any mutation of this host.
    fn apply_prepared_acceptance(&mut self, mut trial: ActiveTrial) {
        // Read before anything below commits: it compares the settled store
        // with the trial's rollback image and asks the analog half whether it
        // raised `$discontinuity` at this candidate.
        let sampled_holds = self.steps_only_sampled_holds(&trial);
        let drive_edge = self.drive_edge(&trial);
        if let Some(standalone) = &mut self.standalone {
            standalone.commit();
        }
        self.prepared_analog.invalidate();
        std::mem::swap(&mut self.state.adc_history, &mut self.scratch.adc_history);
        std::mem::swap(&mut self.state.dac_history, &mut self.scratch.dac_history);
        std::mem::swap(&mut self.state.port_history, &mut self.scratch.port_history);
        self.analog.make_mut().apply_validated_advance_state();
        self.state.accepted_tick = trial.tick;
        self.state.accepted_time = trial.time_seconds;
        self.state.started = true;
        self.state.accepted_steps_sampled_holds = sampled_holds;
        if drive_edge.is_some() {
            self.state.accepted_drive_edge = drive_edge;
        }
        self.state.initial_digital = None;
        std::mem::swap(
            &mut self.state.accepted_adc_transition_times,
            &mut trial.vectors.transition_times,
        );
        // The settle that reported the boundary quiet is the one that saw the
        // solution this acceptance keeps, so its samples are the accepted
        // voltages, and they become the far end of the interval the next
        // timepoint's crossings are interpolated in. Taking them from there
        // rather than asking the caller to hand the accepted solution back is
        // what keeps the two from ever disagreeing about which solution was
        // kept.
        std::mem::swap(
            &mut self.state.accepted_adc_voltages,
            &mut trial.vectors.sampled_adc_voltages,
        );
        std::mem::swap(
            &mut self.state.accepted_adc_decisions,
            &mut trial.vectors.adc_decisions,
        );
        // And the probe bank the same settle sampled becomes what a process
        // waking on its own schedule at a later tick reads, for the same
        // reason: it is the analog solution this acceptance kept.
        std::mem::swap(
            &mut self.state.accepted_probe_values,
            &mut trial.vectors.probe_values,
        );
        self.scratch.trial = trial.vectors;
        // A new accepted point is a new interval: see [`CandidateLedger::clear`].
        self.scratch.ledger.clear();
        drop(trial.rollback);
        self.lower_digital_edges();
    }

    /// Whether the open trial can be kept as the held equilibrium.
    ///
    /// Non-mutating, so a circuit can validate every instance before it
    /// promotes any: the trial is a non-probe time-zero trial whose boundary
    /// the last settle found quiet, with no interpolated event pending, and
    /// the analog half's candidate passes its own advance validation.
    #[doc(hidden)]
    pub fn validate_equilibrium(&self) -> Result<(), MixedSignalError> {
        let trial = self
            .trial
            .as_ref()
            .ok_or_else(|| MixedSignalError::TrialProtocol {
                detail: "there is no active trial to keep as the held equilibrium".into(),
            })?;
        if trial.probe || trial.time_seconds != 0.0 || trial.timestep_seconds != 0.0 {
            return Err(MixedSignalError::TrialProtocol {
                detail: "only a committable time-zero trial can be kept as the held equilibrium"
                    .into(),
            });
        }
        if trial.observation_refinement.is_some() || !trial.bridges_quiet {
            return Err(MixedSignalError::TrialProtocol {
                detail: "the held equilibrium requires a settled, quiet boundary".into(),
            });
        }
        self.analog.validate_advance_state().map_err(analog_error)
    }

    /// Keep the open trial as the held equilibrium. Called only after
    /// [`Self::validate_equilibrium`] accepted it on every instance.
    ///
    /// What the settle produced is promoted and nothing else moves: the
    /// discrete state is the settled one, the A/D decisions and probe samples
    /// become the accepted bank, the discrete inputs keep the values the analog
    /// half was evaluated with, and the analog half takes its validated
    /// acceptance. No time is accepted — `started` stays false and the accepted
    /// time stays zero — so the next trial at time zero is still the operating
    /// point; it starts from this settled state, because the initial-state
    /// image a time-zero trial would otherwise restart from is dropped.
    #[doc(hidden)]
    pub fn apply_equilibrium(&mut self) {
        let Some(mut trial) = self.trial.take() else {
            return;
        };
        if let Some(standalone) = &mut self.standalone {
            standalone.commit();
        }
        self.prepared_analog.invalidate();
        self.analog.make_mut().apply_validated_advance_state();
        self.state.initial_digital = None;
        std::mem::swap(
            &mut self.state.accepted_adc_transition_times,
            &mut trial.vectors.transition_times,
        );
        std::mem::swap(
            &mut self.state.accepted_adc_voltages,
            &mut trial.vectors.sampled_adc_voltages,
        );
        std::mem::swap(
            &mut self.state.accepted_adc_decisions,
            &mut trial.vectors.adc_decisions,
        );
        std::mem::swap(
            &mut self.state.accepted_probe_values,
            &mut trial.vectors.probe_values,
        );
        self.scratch.trial = trial.vectors;
        self.scratch.ledger.clear();
        drop(trial.rollback);
        self.lower_digital_edges();
    }

    /// This instance's half of a held-equilibrium image: its boundary
    /// structure and the accepted decision bank its time-zero settle kept.
    /// The discrete state itself is the coordinator's; the analog half is
    /// rebuilt with the circuit and is not part of the image.
    #[doc(hidden)]
    pub fn equilibrium_image(&self) -> Result<HostEquilibriumImage, String> {
        self.require_idle("capture a held equilibrium")
            .map_err(|error| error.to_string())?;
        if !self.digital_started || self.state.started {
            return Err(format!(
                "mixed Verilog-AMS instance '{}' holds no time-zero equilibrium",
                self.instance
            ));
        }
        Ok(HostEquilibriumImage {
            instance: self.instance.clone(),
            topology: self.participant_topology()?,
            adc_voltages: self.state.accepted_adc_voltages.clone(),
            adc_decisions: self.state.accepted_adc_decisions.clone(),
            adc_transition_times: self.state.accepted_adc_transition_times.clone(),
            probe_values: self.state.accepted_probe_values.clone(),
        })
    }

    /// Adopt a held-equilibrium image captured on another elaboration of this
    /// circuit, iff this instance's boundary structure is the image's.
    /// Returns `false`, changing nothing, when it is not.
    #[doc(hidden)]
    pub fn adopt_equilibrium_image(
        &mut self,
        image: &HostEquilibriumImage,
    ) -> Result<bool, String> {
        self.require_idle("adopt a held equilibrium")
            .map_err(|error| error.to_string())?;
        if image.instance != self.instance
            || image.topology != self.participant_topology()?
            || image.adc_decisions.len() != self.state.accepted_adc_decisions.len()
            || image.probe_values.len() != self.state.accepted_probe_values.len()
        {
            return Ok(false);
        }
        self.prepared_analog.invalidate();
        self.state.initial_digital = None;
        self.state
            .accepted_adc_voltages
            .clone_from(&image.adc_voltages);
        self.state
            .accepted_adc_decisions
            .clone_from(&image.adc_decisions);
        self.state
            .accepted_adc_transition_times
            .clone_from(&image.adc_transition_times);
        self.state
            .accepted_probe_values
            .clone_from(&image.probe_values);
        self.scratch.ledger.clear();
        Ok(true)
    }

    /// This module's own A/D bridges as a threshold finding reads them: the
    /// sensed pair, both thresholds, and whether the bit they publish is X.
    #[doc(hidden)]
    pub fn boundary_thresholds(&self) -> impl Iterator<Item = BoundaryThreshold<'_>> + '_ {
        self.state
            .bridges
            .adc
            .iter()
            .filter(|bridge| !bridge.root_only)
            .map(|bridge| BoundaryThreshold {
                signal: &bridge.signal_name,
                positive: bridge.positive,
                negative: bridge.negative,
                low: bridge.low,
                high: bridge.high,
                undefined: self
                    .state
                    .digital
                    .read(bridge.driven_signal())
                    .is_some_and(|value| value.bit(bridge.bit) == FourStateBit::Unknown),
            })
    }

    /// Stamp the small-signal conductance of this module's own D/A bridges at
    /// the held state (S3): a bridge driving 0, 1 or X is its level behind
    /// `1 / R`, which linearizes to that conductance; one driving Z is open.
    #[doc(hidden)]
    pub fn stamp_small_signal_bridges(&self, mut matrix_add: impl FnMut(usize, usize, f64)) {
        for bridge in &self.state.bridges.dac {
            let Some(value) = self.state.digital.read(bridge.signal) else {
                continue;
            };
            if bridge.driven_level(value.bit(bridge.bit)).is_none() {
                continue;
            }
            let conductance = 1.0 / bridge.resistance;
            let positive = matrix_row(bridge.positive);
            let negative = matrix_row(bridge.negative);
            if let Some(row) = positive {
                matrix_add(row, row, conductance);
            }
            if let Some(row) = negative {
                matrix_add(row, row, conductance);
            }
            if let (Some(positive), Some(negative)) = (positive, negative) {
                matrix_add(positive, negative, -conductance);
                matrix_add(negative, positive, -conductance);
            }
        }
    }

    /// The thermal-noise conductances of this module's own D/A bridges at the
    /// held state, as `(positive, negative, conductance)` (S11): every bridge
    /// not driving Z is a physical driver behind its output resistance.
    #[doc(hidden)]
    pub fn bridge_noise_conductances(&self) -> Vec<(usize, usize, f64)> {
        self.state
            .bridges
            .dac
            .iter()
            .filter(|bridge| {
                self.state
                    .digital
                    .read(bridge.signal)
                    .is_some_and(|value| bridge.driven_level(value.bit(bridge.bit)).is_some())
            })
            .map(|bridge| (bridge.positive, bridge.negative, 1.0 / bridge.resistance))
            .collect()
    }

    /// Put a trial back the way it found things, and take its vectors back.
    ///
    /// The three refusals that unwind a trial — a failed advance validation, a
    /// chattering boundary, and [`Self::reject_trial`] — differ only in what
    /// they report, so they say what they undo in one place. The two analysis
    /// setters put the device's own inputs back and cannot be refused for
    /// values the device was holding a moment ago; if one is, the refusal worth
    /// reporting is the caller's rather than a consequence of it.
    fn unwind(&mut self, trial: ActiveTrial) {
        if let Some(standalone) = &mut self.standalone {
            standalone.reject();
        }
        self.state.digital = trial.rollback;
        for (input, value) in self
            .discrete_inputs
            .iter()
            .zip(&trial.vectors.discrete_inputs)
        {
            for (slot, lane) in [input.variable, input.validity].into_iter().zip(*value) {
                let _ = self.analog.make_mut().sample_discrete_state(slot, lane);
            }
        }
        let _ = self.undo_analog_inputs(trial.analog_inputs);
        let _ = self
            .analog
            .make_mut()
            .restore_evaluation_state(&trial.vectors.analog_evaluation);
        self.scratch.trial = trial.vectors;
    }

    /// Restore every digital, event and driver bit to the state at
    /// [`begin_trial`](Self::begin_trial).
    ///
    /// Also restore scalar solver inputs, externally supplied discrete state
    /// and the ordinary evaluation-variable image. The bridge tables cannot
    /// have moved, because adding one requires an idle host. The accepted bank
    /// cannot have moved, because [`Self::accept_trial`] is its only writer.
    /// The analog device's accepted operator history remains unchanged: a trial
    /// that does not reach
    /// `accept_trial` never reaches `apply_validated_advance_state`, which is
    /// the only promotion of a candidate into the device's accepted record, so
    /// what a rejected trial leaves behind is candidate state the next
    /// evaluation recomputes from the same accepted record. [`Self::analog`]
    /// carries the argument in full.
    pub fn reject_trial(&mut self) -> Result<(), MixedSignalError> {
        let trial = self
            .trial
            .take()
            .ok_or_else(|| MixedSignalError::TrialProtocol {
                detail: "there is no active trial to reject".into(),
            })?;
        let inputs = trial.analog_inputs;
        if trial.probe && trial.bridges_quiet {
            self.record_boundary_probe(trial.time_seconds);
        }
        self.unwind(trial);
        // Reported here and swallowed in the other two unwinds, because this
        // is the one that has no refusal of its own to report.
        self.undo_analog_inputs(inputs)
    }

    /// Interpolated analog time of the most recent accepted transition on an
    /// A/D bridge signal, in seconds and unquantized.
    ///
    /// `None` when that bridge has not transitioned since the module started.
    ///
    /// Restricted to the tests that pin the interpolation because there is no
    /// production reader yet: the engine route that would carry this into a
    /// digital trace does not exist, and a getter published ahead of its
    /// caller is a public commitment made on a guess about what the caller
    /// will want. The interpolation itself is not test-only — it decides the
    /// tick a transition is published into on every run.
    #[cfg(test)]
    fn last_transition_time(&self, signal: &str) -> Result<Option<f64>, MixedSignalError> {
        let id = self.state.digital.signal(signal)?;
        self.state
            .bridges
            .adc
            .iter()
            .position(|bridge| bridge.signal == Some(id))
            .map(|index| self.state.accepted_adc_transition_times[index])
            .ok_or_else(|| MixedSignalError::InvalidBridge {
                detail: format!("`{signal}` is not an A/D bridge on this module"),
            })
    }

    /// Capture a restart image. Speculative state is never checkpointable.
    pub fn checkpoint(&self) -> Result<MixedSignalCheckpoint, MixedSignalError> {
        if self.state.digital.is_view() && self.standalone.is_none() {
            return Err(MixedSignalError::TrialProtocol {
                detail: "a circuit-owned digital domain requires a circuit checkpoint".into(),
            });
        }
        if !self.digital_started {
            return Err(MixedSignalError::TrialProtocol {
                detail: "cannot checkpoint a mixed module before digital execution starts".into(),
            });
        }
        if self.trial.is_some() {
            return Err(MixedSignalError::TrialProtocol {
                detail: "cannot checkpoint an unaccepted mixed trial".into(),
            });
        }
        let analog_checkpoint = self.analog.checkpoint_state().map_err(analog_error)?;
        Ok(MixedSignalCheckpoint {
            source_digest: self.source_digest.clone(),
            analog_checkpoint,
            analog: self.analog.clone(),
            analog_inputs: self.analog_inputs,
            state: self.state.clone(),
            standalone: self.standalone.clone(),
        })
    }

    /// Restore a checkpoint into a freshly compiled semantically identical
    /// host, validating analog and source identity before mutation.
    pub fn restore(&mut self, checkpoint: &MixedSignalCheckpoint) -> Result<(), MixedSignalError> {
        self.require_idle("restore a checkpoint")?;
        if (self.state.digital.is_view() && self.standalone.is_none())
            || (checkpoint.state.digital.is_view() && checkpoint.standalone.is_none())
        {
            return Err(MixedSignalError::TrialProtocol {
                detail: "a circuit-owned digital domain requires a circuit checkpoint".into(),
            });
        }
        if checkpoint.source_digest != self.source_digest {
            return Err(MixedSignalError::TrialProtocol {
                detail: "checkpoint source identity does not match this mixed module".into(),
            });
        }
        self.analog
            .validate_checkpoint_state(&checkpoint.analog_checkpoint)
            .map_err(analog_error)?;
        let mut standalone = checkpoint.standalone.clone();
        if let (Some(restored), Some(current)) = (&mut standalone, &self.standalone) {
            restored.retain_policy_from(current);
        }
        self.analog = checkpoint.analog.clone();
        self.prepared_analog.invalidate();
        self.analog_inputs = checkpoint.analog_inputs;
        self.state = checkpoint.state.clone();
        self.standalone = standalone;
        self.digital_started = true;
        self.scratch.ledger.clear();
        self.solved_step_kept = false;
        self.max_circuit_node = (0..self.analog.num_terminals())
            .map(|terminal| self.analog.node_for_terminal(terminal))
            .chain(
                self.state
                    .bridges
                    .adc
                    .iter()
                    .flat_map(|bridge| [bridge.positive, bridge.negative]),
            )
            .chain(
                self.state
                    .bridges
                    .dac
                    .iter()
                    .flat_map(|bridge| [bridge.positive, bridge.negative]),
            )
            .max()
            .unwrap_or(0);
        Ok(())
    }

    /// Read a digital signal without changing scheduling state.
    pub fn read_digital(&self, signal: &str) -> Result<String, MixedSignalError> {
        let id = self.state.digital.signal(signal)?;
        Ok(self
            .state
            .digital
            .read(id)
            .map(FourStateValue::spelling)
            .unwrap_or_default())
    }

    fn record_boundary_probe(&mut self, time: f64) {
        let history = &mut self.scratch.ledger;
        let bridges = &self.state.bridges;
        if history.probe_time != Some(time)
            || history.adc.len() != bridges.adc.len()
            || history.dac.len() != bridges.dac.len()
            || history.ports.len() != self.event_ports.len()
        {
            history.probe_time = Some(time);
            history.probes = 0;
            history
                .adc
                .resize(bridges.adc.len(), BoundaryNetHistory::default());
            history
                .dac
                .resize(bridges.dac.len(), BoundaryNetHistory::default());
            history
                .ports
                .resize(self.event_ports.len(), BoundaryNetHistory::default());
            history.adc.fill(BoundaryNetHistory::default());
            history.dac.fill(BoundaryNetHistory::default());
            history.ports.fill(BoundaryNetHistory::default());
            history.states.clear();
        }
        if time == 0.0 {
            // The operating point's candidate: the joint state as well, which
            // is what a cycle is recognised by.
            let digital = &self.state.digital;
            let scratch = &mut history.state_scratch;
            scratch.clear();
            scratch.extend(operating_point_state_nets(bridges, &self.event_ports).map(
                |(_, signal, bit)| {
                    state_code(
                        digital
                            .read(signal)
                            .map_or(FourStateBit::HighImpedance, |value| value.bit(bit)),
                    )
                },
            ));
            if history
                .states
                .back()
                .is_none_or(|last| **last != scratch[..])
            {
                if history.states.len() == OPERATING_POINT_STATE_HISTORY {
                    history.states.pop_front();
                }
                history.states.push_back(scratch[..].into());
            }
        }
        let record = |signal, bit, entry: &mut BoundaryNetHistory| {
            let bit = self
                .state
                .digital
                .read(signal)
                .map_or(FourStateBit::HighImpedance, |value| value.bit(bit));
            if entry.filled == 0 || entry.recent & 3 != BoundaryNetHistory::code(bit) {
                // Rejected probes of one timepoint: every retained sample is a
                // transition the solver produced, and there is no schedule to
                // attribute one to inside a single tick.
                entry.push(
                    bit,
                    if entry.filled == 0 {
                        BoundaryMove::Still
                    } else {
                        BoundaryMove::Unexplained
                    },
                );
            }
        };
        for (bridge, entry) in bridges.adc.iter().zip(&mut history.adc) {
            if let Some(signal) = bridge.signal {
                record(signal, bridge.bit, entry);
            }
        }
        for (bridge, entry) in bridges.dac.iter().zip(&mut history.dac) {
            record(bridge.signal, bridge.bit, entry);
        }
        for (port, entry) in self.event_ports.iter().zip(&mut history.ports) {
            if let Some((bit, _)) = port.converted_bit() {
                record(port.signal, bit, entry);
            }
        }
        history.probes = history.probes.saturating_add(1);
    }

    /// One converted port bit, spelled as [`boundary_net_name`] spells a
    /// bridge's net, so a diagnostic names it the same way whichever side
    /// stamps the electrical conversion.
    fn event_port_net_name(&self, port: &EventPort, bit: u32) -> String {
        let width = self
            .state
            .digital
            .read(port.signal)
            .map_or(0, FourStateValue::width);
        let plan = self.state.digital.plan();
        boundary_net_name(
            plan.signal(port.signal)
                .map_or("", |signal| signal.name.as_str()),
            bit,
            width,
            self.state.digital.declared_range(port.signal),
        )
    }

    /// Describe observed switching only after the caller has exhausted its
    /// convergence recovery. These samples never decide whether a solve passes.
    ///
    /// The ledger is passed in rather than read off the host because the
    /// circuit's scheduler owns one per enrolled instance and parks it there
    /// between trials: the caller that renders this is asking after the trial
    /// that recorded the samples has already handed them back. A standalone
    /// host answers with [`Self::candidate_ledger`], which is its own.
    ///
    /// A net is named once it has switched `minimum_run` times: repeatedly
    /// for a failure on its own, once for one that followed an accepted edge.
    #[doc(hidden)]
    pub fn rejected_probe_activity(
        &self,
        ledger: &CandidateLedger,
        time: f64,
        minimum_run: u32,
    ) -> Option<String> {
        let (nets, elided) = self.rejected_probe_nets(ledger, time, minimum_run)?;
        let omitted = if elided == 0 {
            String::new()
        } else {
            format!("; {elided} additional switching nets omitted")
        };
        let repeated = if minimum_run > 1 { "repeated " } else { "" };
        let nets: Vec<String> = nets.iter().map(BoundaryNetActivity::to_string).collect();
        Some(format!(
            "mixed Verilog-AMS instance '{}' observed {repeated}boundary switching at t={time:e}s during {} rejected solver probes (retaining the last transition values): {}{omitted}",
            self.instance,
            ledger.probes,
            nets.join("; "),
        ))
    }

    /// The cycle a failed operating point's rejected solves went round through
    /// this module's boundary, when they went round one.
    ///
    /// An operating point on a mixed design is the coupled t = 0 fixed point:
    /// a discrete state whose analog solution decides that same state again.
    /// Every solve settles the boundary at its iterate, so the sequence of
    /// joint boundary states the solves settled to is the iteration's
    /// discrete trajectory. One that ends by returning, again and again, to a
    /// state it had left ([`MIN_OPERATING_POINT_REVISITS`] times at least) has
    /// gone round a loop: each state it visits makes the analog solution
    /// decide another one. When a net the module reads and a net it drives
    /// both toggle in that turn, a change of the read reaches the drive
    /// through the module's processes, and the drive reaches the read back
    /// through the circuit, the loop runs through the module and the analog
    /// circuit, and no discrete state on it is consistent. Without the path
    /// back, the read toggled because the analog solve around it wandered,
    /// and the module only followed it.
    ///
    /// Read only once the solver has spent every aid, so nothing here decides
    /// whether a solve converges: a design whose boundary settles after a few
    /// toggles converges exactly as it would without this.
    ///
    /// `event_drivers` names who drives an event net from outside the module
    /// — the code models and other instances on it — for the nets the module
    /// reads directly rather than through a converter. `joined` says whether
    /// two circuit nodes (analog nodes or event nets) reach one another
    /// through the circuit outside this module's processes.
    #[doc(hidden)]
    pub fn operating_point_cycle(
        &self,
        ledger: &CandidateLedger,
        event_drivers: &dyn Fn(usize) -> Vec<String>,
        joined: &dyn Fn(usize, usize) -> bool,
    ) -> Option<String> {
        if ledger.probe_time != Some(0.0) {
            return None;
        }
        let (start, returns) = operating_point_cycle_span(&ledger.states)?;
        let turn: Vec<&[u8]> = ledger.states.range(start..).map(|state| &**state).collect();
        let nets: Vec<_> =
            operating_point_state_nets(&self.state.bridges, &self.event_ports).collect();
        // States recorded under another wiring say nothing about this one.
        if turn.iter().any(|state| state.len() != nets.len()) {
            return None;
        }
        let toggling: Vec<_> = nets
            .iter()
            .enumerate()
            .filter_map(|(index, &(net, signal, bit))| {
                let values: Vec<u8> = turn.iter().map(|state| state[index]).collect();
                let moves = values.windows(2).filter(|pair| pair[0] != pair[1]).count();
                (moves > 0).then_some((net, signal, bit, values, moves))
            })
            .collect();
        let direction = |net: StateNet| match net {
            StateNet::Adc(_) => (true, false),
            StateNet::Dac(_) => (false, true),
            StateNet::Port(index) => {
                use rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection as D;
                match self.event_ports[index].direction {
                    D::Input => (true, false),
                    D::Output => (false, true),
                    D::Inout => (true, true),
                }
            }
        };
        let reads: std::collections::BTreeSet<DigitalSignalId> = toggling
            .iter()
            .filter(|(net, ..)| direction(*net).0)
            .map(|(_, signal, ..)| *signal)
            .collect();
        // The processes on the loop: those a change of a toggling read wakes,
        // directly or through the nets the woken ones write. A drive is in
        // the loop when one of them writes it.
        let processes = &self.state.digital.plan().processes;
        let woken = self.woken_from(&reads);
        let loop_writers = |signal: DigitalSignalId| -> Vec<String> {
            processes
                .iter()
                .zip(&woken)
                .filter(|(process, on_loop)| {
                    **on_loop && super::host::process_writes(process).contains(&signal)
                })
                .map(|(process, _)| self.process_name(process))
                .collect()
        };
        // The loop closes when some toggling read reaches, through the
        // module's processes, a toggling drive on another net that reaches it
        // back through the circuit.
        let nodes = |net: StateNet| -> [usize; 2] {
            match net {
                StateNet::Adc(index) => {
                    let bridge = &self.state.bridges.adc[index];
                    [bridge.positive, bridge.negative]
                }
                StateNet::Dac(index) => {
                    let bridge = &self.state.bridges.dac[index];
                    [bridge.positive, bridge.negative]
                }
                StateNet::Port(index) => [self.event_ports[index].node, 0],
            }
        };
        let closes = toggling.iter().filter(|(net, ..)| direction(*net).0).any(
            |&(read, read_signal, ..)| {
                let woken = self.woken_from(&std::iter::once(read_signal).collect());
                toggling.iter().any(|&(drive, drive_signal, ..)| {
                    direction(drive).1
                        && drive_signal != read_signal
                        && processes.iter().zip(&woken).any(|(process, on_loop)| {
                            *on_loop && super::host::process_writes(process).contains(&drive_signal)
                        })
                        && nodes(drive)
                            .iter()
                            .any(|&from| nodes(read).iter().any(|&to| joined(from, to)))
                })
            },
        );
        if !closes {
            return None;
        }
        let rendered: Vec<String> = toggling
            .iter()
            .filter_map(|(net, signal, bit, values, moves)| {
                let moves = u32::try_from(*moves).unwrap_or(u32::MAX);
                let mut activity = match *net {
                    StateNet::Adc(index) => {
                        let bridge = &self.state.bridges.adc[index];
                        self.adc_activity(bridge, bridge.reported_node()?, moves)
                    }
                    StateNet::Dac(index) => {
                        self.dac_activity(&self.state.bridges.dac[index], moves)
                    }
                    StateNet::Port(index) => {
                        let port = &self.event_ports[index];
                        match port.converted_bit() {
                            Some((bit, node)) => self.port_activity(port, bit, node, moves),
                            None => self.direct_port_activity(port, *bit, moves, event_drivers),
                        }
                    }
                };
                if !activity.read_by_module {
                    activity.drivers = loop_writers(*signal);
                }
                // The pattern is the evidence, and the last few values show it.
                let shown = values.len().saturating_sub(BOUNDARY_VALUE_HISTORY as usize);
                activity.recent = values[shown..]
                    .iter()
                    .map(|code| BoundaryNetHistory::spelling(u16::from(*code)).to_owned())
                    .collect();
                Some(activity.to_string())
            })
            .collect();
        Some(format!(
            "mixed Verilog-AMS instance '{}': the operating point's solves went round a cycle of \
             discrete states and never settled (of the last {} boundary states they settled to, \
             {returns} were returns to the one they ended in): {}. The discrete state has no \
             consistent value at the operating point; the circuit is astable",
            self.instance,
            turn.len(),
            rendered.join("; "),
        ))
    }

    /// Which of this module's processes a change of any of `reads` wakes,
    /// directly or through the nets the woken ones write, parallel to the
    /// plan's processes: the static path a loop through the module takes. A
    /// process that waits on none of those nets, such as an `initial` block
    /// that sets a start value, is not on it.
    fn woken_from(&self, reads: &std::collections::BTreeSet<DigitalSignalId>) -> Vec<bool> {
        let processes = &self.state.digital.plan().processes;
        let mut woken = vec![false; processes.len()];
        let mut reached = reads.clone();
        let mut frontier: Vec<DigitalSignalId> = reads.iter().copied().collect();
        while let Some(signal) = frontier.pop() {
            for (index, process) in processes.iter().enumerate() {
                if woken[index] || !super::host::process_reads(process).contains(&signal) {
                    continue;
                }
                woken[index] = true;
                for written in super::host::process_writes(process) {
                    if reached.insert(written) {
                        frontier.push(written);
                    }
                }
            }
        }
        woken
    }

    /// A logic port on the shared event domain with no converter of its own,
    /// as a boundary diagnostic names it: its event net, who drives that net
    /// from outside the module, and for an input the processes it wakes.
    fn direct_port_activity(
        &self,
        port: &EventPort,
        bit: u32,
        moves: u32,
        event_drivers: &dyn Fn(usize) -> Vec<String>,
    ) -> BoundaryNetActivity {
        let read_by_module = port.direction
            != rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output;
        let signal = self.event_port_net_name(port, bit);
        BoundaryNetActivity {
            deck: self.deck_net_name(port.node, &signal),
            signal,
            node: Some(port.node),
            read_by_module,
            converter: None,
            wakes: if read_by_module {
                self.waking(Some(port.signal))
            } else {
                Vec::new()
            },
            drivers: if read_by_module {
                event_drivers(port.node)
            } else {
                Vec::new()
            },
            moves,
            recent: Vec::new(),
        }
    }

    /// Every boundary net that switched `minimum_run` times in the rejected
    /// probes at `time`, at most 32, with how many more did.
    fn rejected_probe_nets(
        &self,
        ledger: &CandidateLedger,
        time: f64,
        minimum_run: u32,
    ) -> Option<(Vec<BoundaryNetActivity>, usize)> {
        let history = ledger;
        if history.probe_time != Some(time) {
            return None;
        }
        let mut nets = Vec::new();
        let mut elided = 0;
        // The participant is named only for a net that switched, so the
        // spelling of one that did not is never built.
        let mut note = |entry: &BoundaryNetHistory, net: &dyn Fn(u32) -> BoundaryNetActivity| {
            if entry.run < minimum_run.max(1) {
                return;
            }
            if nets.len() == 32 {
                elided += 1;
                return;
            }
            let mut net = net(entry.run);
            net.recent = entry.values();
            nets.push(net);
        };
        for (bridge, entry) in self.state.bridges.adc.iter().zip(&history.adc) {
            if let Some(node) = bridge.reported_node() {
                note(entry, &|moves| self.adc_activity(bridge, node, moves));
            }
        }
        for (bridge, entry) in self.state.bridges.dac.iter().zip(&history.dac) {
            note(entry, &|moves| self.dac_activity(bridge, moves));
        }
        for (port, entry) in self.event_ports.iter().zip(&history.ports) {
            if let Some((bit, node)) = port.converted_bit() {
                note(entry, &|moves| self.port_activity(port, bit, node, moves));
            }
        }
        (!nets.is_empty()).then_some((nets, elided))
    }

    /// One of the module's own A/D bridges as a boundary diagnostic names
    /// it, with the processes its decision wakes; `recent` is the caller's.
    fn adc_activity(
        &self,
        bridge: &AdcBridge,
        node: Option<usize>,
        moves: u32,
    ) -> BoundaryNetActivity {
        BoundaryNetActivity {
            deck: node.and_then(|node| self.deck_net_name(node, &bridge.signal_name)),
            signal: bridge.signal_name.clone(),
            node,
            read_by_module: true,
            converter: None,
            wakes: self.waking(bridge.signal),
            drivers: Vec::new(),
            moves,
            recent: Vec::new(),
        }
    }

    /// One of the module's own D/A bridges as a boundary diagnostic names it.
    fn dac_activity(&self, bridge: &DacBridge, moves: u32) -> BoundaryNetActivity {
        BoundaryNetActivity {
            deck: self.deck_net_name(bridge.positive, &bridge.signal_name),
            signal: bridge.signal_name.clone(),
            node: Some(bridge.positive),
            read_by_module: false,
            converter: None,
            wakes: Vec::new(),
            drivers: Vec::new(),
            moves,
            recent: Vec::new(),
        }
    }

    /// The deck's name for boundary node `node`, when it is not `signal`.
    fn deck_net_name(&self, node: usize, signal: &str) -> Option<String> {
        self.boundary_net_names
            .get(&node)
            .filter(|name| !name.eq_ignore_ascii_case(signal))
            .cloned()
    }

    /// One converted port bit as a boundary diagnostic names it: the deck
    /// converter it crosses, and for an input the processes it wakes.
    fn port_activity(
        &self,
        port: &EventPort,
        bit: u32,
        node: usize,
        moves: u32,
    ) -> BoundaryNetActivity {
        let read_by_module = port.direction
            == rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input;
        let signal = self.event_port_net_name(port, bit);
        BoundaryNetActivity {
            deck: self.deck_net_name(node, &signal),
            signal,
            node: Some(node),
            read_by_module,
            converter: port.converter.clone(),
            wakes: if read_by_module {
                self.waking(Some(port.signal))
            } else {
                Vec::new()
            },
            drivers: Vec::new(),
            moves,
            recent: Vec::new(),
        }
    }

    /// This instance's candidate ledger.
    ///
    /// What it holds depends on who owns it. An enrolled instance's ledger is
    /// parked on the circuit's scheduler between trials and installed here only
    /// for the life of one, so reading it from outside a trial reads the parked
    /// copy's place-holder; the circuit reads the scheduler's. A standalone
    /// host is never parked and this is always its own.
    ///
    /// Test-only: the production reader of a parked ledger is the circuit,
    /// which holds the scheduler's own vector.
    #[cfg(test)]
    pub(crate) fn candidate_ledger(&self) -> &CandidateLedger {
        &self.scratch.ledger
    }

    /// What the open trial has published on each A/D bridge so far: whether
    /// this trial moved it, and the instant it crossed at.
    ///
    /// Test-only, and in bridge order, which is enough to compare two settles:
    /// the publication order is `(crossing, host, bridge)` by law, so two
    /// records that agree bridge by bridge agree on the order as well.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn trial_boundary_record(&self) -> Vec<(bool, Option<f64>)> {
        self.trial.as_ref().map_or_else(Vec::new, |trial| {
            trial
                .vectors
                .adc_moved
                .iter()
                .copied()
                .zip(trial.vectors.transition_times.iter().copied())
                .collect()
        })
    }

    /// Lend this instance the candidate ledger the circuit parked for it, and
    /// take back whatever it was holding.
    ///
    /// A swap rather than a move, so exactly one copy of the facts is live at
    /// any instant and the trial's own `Drop` puts them back by calling this a
    /// second time. Neither side allocates: both vectors keep the capacity the
    /// last candidate left them.
    #[doc(hidden)]
    pub fn install_candidate_ledger(&mut self, ledger: &mut CandidateLedger) {
        std::mem::swap(&mut self.scratch.ledger, ledger);
    }

    /// The boundary histories this trial's acceptance would produce.
    ///
    /// Computed rather than applied, so the caller can refuse before anything
    /// is committed. A net whose signal has disappeared from the store — which
    /// `stamp` and `dac_values` both refuse on — is recorded as high impedance
    /// rather than skipped, so the parallel indexing holds.
    fn fold_boundary_histories(&self, trial: &ActiveTrial, histories: &mut BoundaryHistories) {
        let BoundaryHistories { adc, dac, ports } = histories;
        let read_bit = |signal, bit| {
            self.state
                .digital
                .read(signal)
                .map_or(FourStateBit::HighImpedance, |value| value.bit(bit))
        };
        // One reading of this timepoint, shared by every net on it: whether a
        // process was due to run here is a fact about the timepoint, not about
        // a bridge.
        let classify = |moved: bool| match (moved, trial.scheduled_activation) {
            (false, _) => BoundaryMove::Still,
            (true, true) => BoundaryMove::Scheduled,
            (true, false) => BoundaryMove::Unexplained,
        };
        adc.clear();
        for (index, bridge) in self.state.bridges.adc.iter().enumerate() {
            let mut entry = self
                .state
                .adc_history
                .get(index)
                .copied()
                .unwrap_or_default();
            entry.push(
                if bridge.root_only {
                    trial.vectors.adc_decisions[index].unwrap_or(FourStateBit::Unknown)
                } else {
                    read_bit(bridge.driven_signal(), bridge.bit)
                },
                classify(trial.vectors.adc_moved.get(index).copied().unwrap_or(false)),
            );
            adc.push(entry);
        }
        dac.clear();
        for (index, bridge) in self.state.bridges.dac.iter().enumerate() {
            let mut entry = self
                .state
                .dac_history
                .get(index)
                .copied()
                .unwrap_or_default();
            entry.push(
                read_bit(bridge.signal, bridge.bit),
                classify(trial.vectors.dac_moved.get(index).copied().unwrap_or(false)),
            );
            dac.push(entry);
        }
        // A converted port moved in this trial exactly when its bit differs
        // from the image the trial opened with: the converter, not the host,
        // carries it across the boundary, so there is no per-pass move vector
        // for it and the store is the record.
        ports.clear();
        for (index, port) in self.event_ports.iter().enumerate() {
            let mut entry = self
                .state
                .port_history
                .get(index)
                .copied()
                .unwrap_or_default();
            if let Some((bit, _)) = port.converted_bit() {
                let now = read_bit(port.signal, bit);
                let before = trial
                    .rollback
                    .read(port.signal)
                    .map_or(FourStateBit::HighImpedance, |value| value.bit(bit));
                entry.push(now, classify(now != before));
            }
            ports.push(entry);
        }
    }

    /// The accepted time, once the transient has started.
    pub(crate) fn accepted_seconds(&self) -> Option<f64> {
        self.state.started.then_some(self.state.accepted_time)
    }

    /// Whether the accepted point stepped a digital-to-analog drive: a D/A
    /// bridge or a converted output port whose bit moved there, or a discrete
    /// value the analog equations read at its left limit
    /// ([`Self::accepted_point_stepped_a_read`]).
    ///
    /// A drive moved at a timepoint changes the analog problem from the first
    /// instant after it (`stamp_dac_bridges`, the shared converter's own ramp,
    /// and [`DiscreteAnalogInput::reads_left_limit`]), so the solution accepted
    /// there is the left limit and the interval leaving it starts from a right
    /// limit no accepted sample holds. An A/D crossing found on that interval
    /// cannot be interpolated from the accepted sample: the step the drive took
    /// is inside the chord, and the chord dates a crossing the drive caused at
    /// its first instant somewhere in the middle of the interval — a root the
    /// refinement would then walk towards the accepted point one halving at a
    /// time. See [`Self::boundary_refinement_time`].
    ///
    /// Read from the accepted histories: their two newest values are the bit
    /// before and after the accepted point.
    #[doc(hidden)]
    pub fn accepted_point_stepped_a_drive(&self) -> bool {
        let stepped = |entry: &BoundaryNetHistory| {
            entry.filled >= 2 && (entry.recent ^ (entry.recent >> 2)) & 0b11 != 0
        };
        self.state.dac_history.iter().any(stepped)
            || self
                .event_ports
                .iter()
                .zip(&self.state.port_history)
                .any(|(port, entry)| {
                    port.direction
                        == rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output
                        && port.converted_bit().is_some()
                        && stepped(entry)
                })
            || self.accepted_point_stepped_a_read()
    }

    /// The edge completion this instance asks the stepper for: the end of the
    /// step a discrete value its analog block reads took at the accepted
    /// point, or `None` when none did.
    ///
    /// The accepted point solved the left limit, and the new value acts from
    /// the first instant after it, so it is first solved at whichever point
    /// comes next — left to the stepper, the restart a tenth of the step
    /// before the edge, which put `V(out) <+ d` half its swing 50 ps late on
    /// a 1 ns step. The step is a zero-duration edge, and it completes as a
    /// built-in D/A edge does ([`OFFICIAL_BRIDGE_TIMING_MIN`] after its
    /// instant, `xspice::models::bridges`), so the new value is reported
    /// within a picosecond of the edge and the stepper crosses the
    /// realization and restarts once. Asked again after every acceptance; a
    /// point accepted inside the realization already reports the new value,
    /// and the step out of it is an ordinary one.
    ///
    /// A sampled-and-held input's new sample is no edge and asks for none
    /// ([`Self::candidate_steps_only_sampled_holds`]): the hold changes at
    /// every accepted point, and a completion a picosecond after each one
    /// took the next sample there.
    #[doc(hidden)]
    pub fn read_step_completion(&self) -> Option<f64> {
        let read = !self.state.accepted_steps_sampled_holds && self.accepted_point_stepped_a_read();
        // An analog event at the accepted point is read the same way: its
        // lane acts from the first instant after it
        // ([`VerilogADevice::accepted_event_step`]).
        let event = self.analog.accepted_event_step().is_some();
        (self.state.started && (read || event))
            .then_some(self.state.accepted_time + OFFICIAL_BRIDGE_TIMING_MIN)
    }

    /// Whether a discrete value the analog equations read at its left limit
    /// stepped at the accepted point: the value the accepted solution read
    /// there differs from the value the discrete half settled to there, which
    /// is what the interval leaving the point reads.
    ///
    /// Read off what the device holds against the settled store, so it needs
    /// no record of its own and a checkpoint restores it with both. While a
    /// trial is open the device may already hold the trial's own sample, so
    /// the pair is the one the trial opened with: what the device held, and
    /// the store's rollback image.
    fn accepted_point_stepped_a_read(&self) -> bool {
        let stepped = |input: &DiscreteAnalogInput, held: [f64; 2], settled: &MixedDigital| {
            input.reads_left_limit()
                && input.feeds_equations
                && DiscreteAnalogInput::lanes(read_discrete_value(settled, input)).map(f64::to_bits)
                    != held.map(f64::to_bits)
        };
        match &self.trial {
            Some(trial) => self
                .discrete_inputs
                .iter()
                .zip(&trial.vectors.discrete_inputs)
                .any(|(input, held)| stepped(input, *held, &trial.rollback)),
            None => self.discrete_inputs.iter().any(|input| {
                let held = [input.variable, input.validity]
                    .map(|slot| self.analog.discrete_state_value(slot).unwrap_or(f64::NAN));
                stepped(input, held, &self.state.digital)
            }),
        }
    }

    /// The diagnostic for a boundary that has moved at every accepted timepoint
    /// for too long, or `None` when none has.
    ///
    /// "Too long" counts only the moves no schedule explains — the rule is
    /// [`BoundaryMove`], and the reason it exists is on
    /// [`MAX_CONSECUTIVE_BOUNDARY_FLIPS`]. The reported `moved N times` is that
    /// same count, so the number in the message is the number the ceiling was
    /// compared against.
    fn boundary_flip_run(
        &self,
        histories: &BoundaryHistories,
        tick: u64,
    ) -> Option<MixedSignalError> {
        let tripped = histories
            .adc
            .iter()
            .chain(&histories.dac)
            .chain(&histories.ports)
            .any(|entry| entry.run > MAX_CONSECUTIVE_BOUNDARY_FLIPS);
        if !tripped {
            return None;
        }
        Some(MixedSignalError::BoundaryOscillation {
            tick,
            limit: MAX_CONSECUTIVE_BOUNDARY_FLIPS,
            within_one_timepoint: false,
            nets: self.accepted_boundary_activity(histories, 1),
        })
    }

    /// The loop the accepted histories already show, for a caller that is about
    /// to refuse the run for a reason of its own.
    ///
    /// Every move of a zero-delay loop is now a move at its own accepted point:
    /// a drive acts from the first instant after the point that stepped it, so
    /// the crossing it carries is landed one minimum step later, and that
    /// landing steps the drive again. The run of such points is pinned at the
    /// solver floor, and the stepper's floor guard ends it long before
    /// [`MAX_CONSECUTIVE_BOUNDARY_FLIPS`] does. What the floor guard can say is
    /// that the step will not grow; what it cannot say is why. When every one
    /// of the points it counted also moved a boundary net with nothing
    /// scheduled to explain it, this is why, and these are the participants.
    #[doc(hidden)]
    pub fn accepted_boundary_loop(&self, minimum_run: u32) -> Option<MixedSignalError> {
        let histories = BoundaryHistories {
            adc: self.state.adc_history.clone(),
            dac: self.state.dac_history.clone(),
            ports: self.state.port_history.clone(),
        };
        let longest = histories
            .adc
            .iter()
            .chain(&histories.dac)
            .chain(&histories.ports)
            .map(|entry| entry.run)
            .max()
            .filter(|run| *run >= minimum_run.max(1))?;
        Some(MixedSignalError::BoundaryOscillation {
            tick: self.state.accepted_tick,
            limit: longest,
            within_one_timepoint: false,
            nets: self.accepted_boundary_activity(&histories, minimum_run),
        })
    }

    /// Every boundary net whose run of unexplained accepted moves has reached
    /// `minimum`, rendered busiest first and then in wiring order, so two runs
    /// of one deck report the participants in one order.
    fn accepted_boundary_activity(
        &self,
        histories: &BoundaryHistories,
        minimum: u32,
    ) -> Vec<String> {
        let bridges = &self.state.bridges;
        let minimum = minimum.max(1);
        let mut nets: Vec<BoundaryNetActivity> = bridges
            .adc
            .iter()
            .zip(&histories.adc)
            .filter(|(_, entry)| entry.run >= minimum)
            .filter_map(|(bridge, entry)| {
                let mut net = self.adc_activity(bridge, bridge.reported_node()?, entry.run);
                net.recent = entry.values();
                Some(net)
            })
            .chain(
                bridges
                    .dac
                    .iter()
                    .zip(&histories.dac)
                    .filter(|(_, entry)| entry.run >= minimum)
                    .map(|(bridge, entry)| {
                        let mut net = self.dac_activity(bridge, entry.run);
                        net.recent = entry.values();
                        net
                    }),
            )
            .chain(
                self.event_ports
                    .iter()
                    .zip(&histories.ports)
                    .filter(|(_, entry)| entry.run >= minimum)
                    .filter_map(|(port, entry)| {
                        let (bit, node) = port.converted_bit()?;
                        let mut net = self.port_activity(port, bit, node, entry.run);
                        net.recent = entry.values();
                        Some(net)
                    }),
            )
            .collect();
        nets.sort_by_key(|net| std::cmp::Reverse(net.moves));
        nets.iter().map(BoundaryNetActivity::to_string).collect()
    }

    /// The diagnostic for a trial whose boundary settle never reported quiet.
    ///
    /// Reached from the engine's own settle loop
    /// (`circuit::mixed_signal::settle_to_quiet`), which owns that ceiling
    /// because it owns the Newton pass a moving boundary owes. The nets are the
    /// ones this trial's settles moved, with the values they currently hold —
    /// within one trial there is no history to show, because a settle pass is
    /// not a timepoint.
    #[doc(hidden)]
    pub fn boundary_settle_oscillation(&self, limit: u32) -> MixedSignalError {
        let Some(trial) = self.trial.as_ref() else {
            return MixedSignalError::TrialProtocol {
                detail: "there is no active trial whose boundary could be unsettled".into(),
            };
        };
        let read = |signal, bit| {
            self.state
                .digital
                .read(signal)
                .map_or(FourStateBit::HighImpedance, |value| value.bit(bit))
        };
        let spelling =
            |bit| BoundaryNetHistory::spelling(BoundaryNetHistory::code(bit)).to_string();
        let mut nets: Vec<BoundaryNetActivity> = self
            .state
            .bridges
            .adc
            .iter()
            .zip(&trial.vectors.adc_moved)
            .zip(&trial.vectors.adc_decisions)
            .filter(|((_, moved), _)| **moved)
            .filter_map(|((bridge, moved), decision)| {
                let mut net = self.adc_activity(bridge, bridge.reported_node()?, u32::from(*moved));
                net.recent =
                    vec![spelling(bridge.signal.map_or(
                        decision.unwrap_or(FourStateBit::Unknown),
                        |signal| read(signal, bridge.bit),
                    ))];
                Some(net)
            })
            .chain(
                self.state
                    .bridges
                    .dac
                    .iter()
                    .zip(&trial.vectors.dac_moved)
                    .filter(|(_, moved)| **moved)
                    .map(|(bridge, moved)| {
                        let mut net = self.dac_activity(bridge, u32::from(*moved));
                        net.recent = vec![spelling(read(bridge.signal, bridge.bit))];
                        net
                    }),
            )
            .chain(self.event_ports.iter().filter_map(|port| {
                let (bit, node) = port.converted_bit()?;
                let now = read(port.signal, bit);
                let before = trial
                    .rollback
                    .read(port.signal)
                    .map_or(FourStateBit::HighImpedance, |value| value.bit(bit));
                if now == before {
                    return None;
                }
                let mut net = self.port_activity(port, bit, node, 1);
                net.recent = vec![spelling(now)];
                Some(net)
            }))
            .collect();
        nets.sort_by_key(|net| std::cmp::Reverse(net.moves));
        MixedSignalError::BoundaryOscillation {
            tick: trial.tick,
            limit,
            within_one_timepoint: true,
            nets: nets.iter().map(BoundaryNetActivity::to_string).collect(),
        }
    }

    fn active_tick(&self) -> Result<u64, MixedSignalError> {
        self.trial
            .as_ref()
            .map(|trial| trial.tick)
            .ok_or_else(|| MixedSignalError::TrialProtocol {
                detail: "begin_trial must precede this operation".into(),
            })
    }

    fn require_idle(&self, operation: &str) -> Result<(), MixedSignalError> {
        if self.trial.is_some() {
            return Err(MixedSignalError::TrialProtocol {
                detail: format!("cannot {operation} while a trial is active"),
            });
        }
        Ok(())
    }

    /// Resolve a bridge's signal and check the bit it claims exists.
    ///
    /// Returns the signal and its declared width, because the caller needs the
    /// width to spell the net: one conductor of a vector is `name[bit]` and a
    /// scalar is just `name`, and only the width separates them.
    ///
    /// A width of zero is a real net. It has no bits to bridge, so it is
    /// refused here as well as at the builder, which is the same rule
    /// `add_adc_bridge` and `add_dac_bridge` have always resolved a name
    /// against — the plan is the authority, so the classification and the
    /// lookup cannot disagree.
    fn signal_bit(
        &self,
        signal: &str,
        bit: u32,
    ) -> Result<(DigitalSignalId, u32), MixedSignalError> {
        let id = self.state.digital.signal(signal)?;
        let width = self
            .state
            .digital
            .read(id)
            .map(FourStateValue::width)
            .unwrap_or(0);
        if width == 0 {
            return Err(MixedSignalError::InvalidBridge {
                detail: format!(
                    "bridge signal `{signal}` carries no bits; a real net is not a logic boundary"
                ),
            });
        }
        if bit >= width {
            return Err(MixedSignalError::InvalidBridge {
                detail: format!(
                    "bridge signal `{signal}` is {width} bits wide and has no bit {bit}"
                ),
            });
        }
        Ok((id, width))
    }

    /// Whether this instance adds nothing to a Newton assembly, a residual
    /// evaluation or a static history stamp: its continuous half executes
    /// nothing, it has no A/D or D/A bridge, no analog probe and no discrete
    /// value the continuous half reads, and its discrete half runs in the
    /// shared coordinator. Every port of such an instance is an event net.
    /// The stamps still make their protocol checks for it, and nothing more,
    /// so its cost per trial does not grow with the circuit.
    fn meets_no_equation(&self) -> bool {
        self.analog_idle
            && self.standalone.is_none()
            && self.analog_probes.is_empty()
            && self.discrete_inputs.is_empty()
            && self.state.bridges.adc.is_empty()
            && self.state.bridges.dac.is_empty()
    }

    /// Whether this instance is no more than its view of the circuit's store
    /// once time has started: it meets no equation, no converter stands on
    /// any of its ports, and its discrete half samples nothing analog. A trial
    /// past time zero settles, stamps and accepts nothing for it — what it
    /// does to the instance is refresh its view when a signal it reads moves,
    /// which the coordinator does with or without a trial, putting the view
    /// back itself when the trial is rolled back — so the circuit opens none
    /// on it there. At time zero it takes every trial, as every instance does.
    pub(crate) fn is_view_only(&self) -> bool {
        self.state.digital.is_view()
            && self.meets_no_equation()
            && self.state.digital.plan().analog_probes.is_empty()
            && self
                .event_ports
                .iter()
                .all(|port| port.converted_bit().is_none())
    }

    /// Whether this instance can move the analog solution at an instant one
    /// of its processes runs, other than through the event nets its ports
    /// share: it is more than a view ([`Self::is_view_only`]), or a deck
    /// converter stands on one of its ports. The coordinator finds the rest
    /// of what the analog side can see from these (`lookahead.rs`).
    pub(crate) fn touches_analog(&self) -> bool {
        !self.is_view_only() || self.event_ports.iter().any(|port| port.converter.is_some())
    }

    /// The highest circuit node this instance reads; see
    /// [`Self::validate_solution`].
    pub(crate) fn max_circuit_node(&self) -> usize {
        self.max_circuit_node
    }

    /// Check a candidate solution covers every node this module reads, and,
    /// unless an earlier instance of the same pass already has, that every
    /// entry of it is finite.
    ///
    /// The highest circuit-node id occupies matrix row `id - 1`, so a solution
    /// of `n` entries covers ids up to and including `n`.
    pub(crate) fn validate_solution(
        &self,
        values: &[f64],
        pass: &mut SolutionPass,
    ) -> Result<(), MixedSignalError> {
        if self.max_circuit_node > values.len() {
            return Err(MixedSignalError::TrialProtocol {
                detail: format!(
                    "circuit solution has {} entries but mixed module references circuit node {}",
                    values.len(),
                    self.max_circuit_node
                ),
            });
        }
        if !pass.scanned {
            if values.iter().any(|value| !value.is_finite()) {
                return Err(MixedSignalError::Analog {
                    detail: "circuit solution contains a non-finite voltage".into(),
                });
            }
            pass.scanned = true;
        }
        Ok(())
    }
}

/// One pass of every mixed instance over the same circuit solution.
///
/// Every instance refuses a solution with a non-finite entry. A pass hands
/// each instance the same vector, borrowed unchanged for the whole pass, so
/// the first instance's scan answers for the rest: it refuses exactly where
/// it refused before, and an instance after it would only have found the same
/// finite vector. Scanning per instance cost every instance every node at
/// every assembly. A fresh pass per call is the single-instance entry.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct SolutionPass {
    scanned: bool,
}

/// Put the bits one settle moved, their crossing times, and how each of those
/// was dated into ascending crossing order — the order the analog world
/// produced them in.
///
/// The three vectors are filled in lockstep by `settle_into`, one entry per
/// moved bridge, and they stay aligned through this: a caller that reads
/// `bit_drives[i]`, `crossings[i]` and `endpoint_dated[i]` is reading one
/// transition either side of the reordering. A pass moves a handful of bridges
/// at most — an insertion sort over all three at once is what keeps them
/// aligned without a permutation buffer, and it is stable, so bridges that
/// crossed at the same instant keep bridge order and publish as one bank.
fn order_publications_by_crossing(
    bit_drives: &mut [(usize, FourStateBit)],
    crossings: &mut [(usize, f64)],
    endpoint_dated: &mut [bool],
) {
    debug_assert_eq!(bit_drives.len(), crossings.len());
    debug_assert_eq!(bit_drives.len(), endpoint_dated.len());
    for index in 1..crossings.len() {
        let mut slot = index;
        while slot > 0 && crossings[slot - 1].1 > crossings[slot].1 {
            crossings.swap(slot - 1, slot);
            bit_drives.swap(slot - 1, slot);
            endpoint_dated.swap(slot - 1, slot);
            slot -= 1;
        }
    }
}

/// Fold one settle's moved bits into one whole-signal drive per signal.
///
/// `out` is cleared first and left holding the values [`DigitalHost::force_many`]
/// will publish, in the order the first moved bit of each signal was found —
/// which for a scalar-only boundary is bridge order, exactly what it was when
/// every bridge published its own one-bit value.
///
/// Each signal starts from what it holds now rather than from `x`, because the
/// bits this settle did not move have not changed and a whole-signal write
/// would otherwise erase them. A signal the store cannot read is refused here
/// rather than published as a guess: it is the same disappearance `stamp` and
/// [`read_dac_bits`] refuse on.
///
/// [`DigitalHost::force_many`]: super::host::DigitalHost::force_many
fn compose_bit_drives(
    state: &MixedState,
    bit_drives: &[(usize, FourStateBit)],
    out: &mut Vec<(DigitalSignalId, FourStateValue)>,
) -> Result<(), MixedSignalError> {
    out.clear();
    for &(index, value) in bit_drives {
        let bridge = state
            .bridges
            .adc
            .get(index)
            .expect("a moved bit names the bridge it was sampled from");
        let signal = bridge.driven_signal();
        let slot = match out.iter_mut().find(|(held, _)| *held == signal) {
            Some(slot) => slot,
            None => {
                let current = state.digital.read(signal).cloned().ok_or_else(|| {
                    MixedSignalError::InvalidBridge {
                        detail: format!("A/D signal `{}` disappeared", bridge.signal_name),
                    }
                })?;
                out.push((signal, current));
                out.last_mut().expect("just pushed")
            }
        };
        slot.1.set_bit(bridge.bit, value);
    }
    Ok(())
}

/// The boundary net one bridge carries, as a diagnostic should spell it.
///
/// A scalar boundary is the signal, because the net and the signal are the
/// same conductor. One bit of a vector is `name[bit]`, in the position
/// numbering the discrete half's own bit selects use — so a reader can take
/// the spelling straight back to the module's source.
fn boundary_net_name(signal: &str, bit: u32, width: u32, range: VectorBounds) -> String {
    if width <= 1 {
        signal.to_string()
    } else {
        // `bit` is the position the bridge reads; the module's name for that
        // bit is the range's, and on a `[7:4]` net the two are not the same
        // number.
        format!("{signal}[{}]", range.index_at(i64::from(bit)))
    }
}

/// Read every D/A bridge's driven bit into `out`.
///
/// A free function, and taking the state rather than the host, so a caller can
/// hold the scratch vectors apart from the host while it fills one of them.
/// `out` is cleared first, so its allocation survives from call to call.
/// Whether any D/A bridge holds a bit other than the one `reference` records.
///
/// The comparison a [`read_dac_bits`] pair would make, without the second
/// vector: this answers a yes/no question on the settle path, where allocating
/// or refilling a bank per pass would be paying a vector to learn a bool.
fn dac_bits_differ(
    state: &MixedState,
    reference: &[FourStateBit],
) -> Result<bool, MixedSignalError> {
    if reference.len() != state.bridges.dac.len() {
        return Ok(true);
    }
    for (bridge, was) in state.bridges.dac.iter().zip(reference) {
        let bit = state
            .digital
            .read(bridge.signal)
            .map(|value| value.bit(bridge.bit))
            .ok_or_else(|| MixedSignalError::InvalidBridge {
                detail: format!("D/A signal `{}` disappeared", bridge.signal_name),
            })?;
        if bit != *was {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The value the store holds for one discrete quantity an analog block reads,
/// or `None` when it is X, Z, or not finite.
///
/// The one reader of that question, so what the dating rule compares and what
/// [`MixedSignalHost::sample_discrete_inputs`] hands the analog device cannot
/// disagree about a value. `None` is sampled as an unavailable validity lane;
/// only an executed analog read diagnoses it. Unselected/untaken reads do not
/// invent a numeric value or reject a trial.
fn read_discrete_input(state: &MixedState, input: &DiscreteAnalogInput) -> Option<f64> {
    read_discrete_value(&state.digital, input)
}

/// The discrete half as it stood when an open transient trial began: the left
/// limit at the trial's timepoint, which every analog read but an event body's
/// takes — one rule for every digital-to-analog path, as `stamp_dac_bridges`
/// states it (see [`DiscreteAnalogInput::reads_left_limit`]). An operating
/// point has no "before" and reads the settled state.
fn left_limit_image(trial: Option<&ActiveTrial>) -> Option<&MixedDigital> {
    trial
        .filter(|trial| trial.timestep_seconds > 0.0)
        .map(|trial| &*trial.rollback)
}

/// [`read_discrete_input`] against one image of the discrete half.
fn read_discrete_value(digital: &MixedDigital, input: &DiscreteAnalogInput) -> Option<f64> {
    if let Some(edge) = input.edge {
        return Some(digital_edges::flag(digital.analog_edge(input.signal), edge));
    }
    let value = if digital.is_real(input.signal) {
        digital.read_real(input.signal)
    } else {
        digital
            .read(input.signal)
            .and_then(|value| input.four_state_value(value))
    };
    value.filter(|value| value.is_finite())
}

fn read_discrete_inputs(
    state: &MixedState,
    inputs: &[DiscreteAnalogInput],
    out: &mut Vec<Option<f64>>,
) {
    out.clear();
    out.extend(inputs.iter().map(|input| read_discrete_input(state, input)));
}

/// Whether the store holds a different value for any analog-read discrete
/// quantity than `reference` recorded.
///
/// Compared by bit pattern, as [`MixedSignalHost::sample_discrete_inputs`]
/// compares: a discrete quantity is an exact integer or an exact real the
/// discrete half assigned, and a value that merely rounds to the same one is a
/// different value the analog equations will read differently.
fn discrete_reads_differ(
    state: &MixedState,
    inputs: &[DiscreteAnalogInput],
    reference: &[Option<f64>],
) -> bool {
    if reference.len() != inputs.len() {
        return true;
    }
    inputs.iter().zip(reference).any(|(input, was)| {
        read_discrete_input(state, input).map(f64::to_bits) != was.map(f64::to_bits)
    })
}

fn read_dac_bits(state: &MixedState, out: &mut Vec<FourStateBit>) -> Result<(), MixedSignalError> {
    out.clear();
    for bridge in &state.bridges.dac {
        let bit = state
            .digital
            .read(bridge.signal)
            .map(|value| value.bit(bridge.bit))
            .ok_or_else(|| MixedSignalError::InvalidBridge {
                detail: format!("D/A signal `{}` disappeared", bridge.signal_name),
            })?;
        out.push(bit);
    }
    Ok(())
}

/// Every continuous-net probe's differential potential, out of one circuit
/// solution.
///
/// The same arithmetic an A/D bridge samples with, through the same
/// `node_voltage` — a probe and a bridge that name one node must agree about
/// its voltage, and the way to guarantee that is for there to be one function
/// that answers.
fn fill_analog_probes(
    probes: &[AnalogProbeWiring],
    circuit_voltages: &[f64],
    out: &mut Vec<Option<f64>>,
) {
    out.clear();
    out.extend(probes.iter().map(|probe| probe.sample(circuit_voltages)));
}

fn analog_solver_nodes(analog: &VerilogADevice) -> impl Iterator<Item = usize> + '_ {
    (0..analog.num_terminals())
        .map(|terminal| analog.node_for_terminal(terminal))
        .chain(
            (0..analog.num_internal_nodes()).filter_map(|index| analog.internal_node_index(index)),
        )
        .chain(
            (0..analog.num_branch_unknowns())
                .filter_map(|index| analog.branch_current_index(index)),
        )
}

/// Resolve potential and flow probes to the owning solver's solution indices.
/// Branch identity is resolved before circuit nodes are collapsed.
fn wire_analog_probes(
    canonical_ir: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
    analog: &VerilogADevice,
) -> Result<Vec<AnalogProbeWiring>, MixedSignalError> {
    let probes = &canonical_ir.digital.analog_probes;
    if probes.is_empty() {
        return Ok(Vec::new());
    }
    let terminals: Vec<&str> = analog
        .terminal_names()
        .iter()
        .map(|name| name.as_str())
        .collect();
    let resolve = |net: &str| -> Result<usize, MixedSignalError> {
        if net == "0"
            || canonical_ir
                .hir
                .ground_nodes
                .iter()
                .any(|ground| ground == net)
        {
            return Ok(0);
        }
        if let Some(terminal) = terminals.iter().position(|name| *name == net) {
            return Ok(analog.node_for_terminal(terminal));
        }
        if let Some(index) = canonical_ir
            .hir
            .internal_nodes
            .iter()
            .position(|node| node.name == net)
            && let Some(node) = analog.internal_node_index(index).filter(|node| *node != 0)
        {
            return Ok(node);
        }
        Err(MixedSignalError::InvalidBridge {
            detail: format!(
                "`{net}` is probed from a discrete-domain expression but has no solver-node mapping in module `{}`",
                canonical_ir.mir.module_name
            ),
        })
    };
    use rspice_veriloga::canonical_ir::digital::DigitalAnalogProbeTarget;
    use rspice_veriloga::canonical_ir::digital::DigitalAnalogQuantity as AccessKind;
    let resolve_mir_node = |name: &str| {
        if name == "0"
            || canonical_ir
                .hir
                .ground_nodes
                .iter()
                .any(|ground| ground == name)
        {
            Ok(None)
        } else {
            canonical_ir
                .mir
                .nodes
                .iter()
                .find(|node| node.name == name)
                .map(|node| Some(node.id))
                .ok_or_else(|| MixedSignalError::InvalidBridge {
                    detail: format!("analog flow probe names unknown node `{name}`"),
                })
        }
    };
    probes
        .iter()
        .map(|probe| {
            let (positive, negative, declared) = match &probe.target {
                DigitalAnalogProbeTarget::Variable { name } => {
                    if analog.variable(name).is_none() {
                        return Err(MixedSignalError::InvalidBridge {
                            detail: format!(
                                "analog-owned variable `{name}` has no retained evaluation slot"
                            ),
                        });
                    }
                    return Ok(AnalogProbeWiring::Variable {
                        name: name.to_string(),
                        retained: probe.retained,
                    });
                }
                DigitalAnalogProbeTarget::Nodes { positive, negative } => {
                    (positive.as_str(), negative.as_deref(), None)
                }
                DigitalAnalogProbeTarget::External { path } => {
                    return Ok(AnalogProbeWiring::External {
                        path: path.to_string(),
                        flow: probe.quantity == AccessKind::Flow,
                        call: probe.spelling(),
                    });
                }
                DigitalAnalogProbeTarget::Branch { name } => {
                    let branch = canonical_ir
                        .hir
                        .branches
                        .iter()
                        .find(|branch| branch.name == *name)
                        .ok_or_else(|| MixedSignalError::InvalidBridge {
                            detail: format!("analog probe names undeclared branch `{name}`"),
                        })?;
                    (
                        branch.pos_node.as_str(),
                        Some(branch.neg_node.as_str()),
                        Some(name),
                    )
                }
            };
            if probe.quantity == AccessKind::Potential {
                return Ok(AnalogProbeWiring::Solution {
                    positive: resolve(positive)?,
                    negative: negative.map_or(Ok(0), resolve)?,
                    scale: 1.0,
                });
            }
            // Match authored MIR identities before mapping into the circuit. Tied
            // terminals must not merge distinct branches or their current unknowns.
            let pos = resolve_mir_node(positive)?;
            let neg = negative.map_or(Ok(None), resolve_mir_node)?;
            let unknown = canonical_ir
                .mir
                .branch_unknowns
                .iter()
                .find(|unknown| {
                    unknown.declared_name.as_ref() == declared
                        && ((unknown.pos_node == pos && unknown.neg_node == neg)
                            || (unknown.pos_node == neg && unknown.neg_node == pos))
                })
                .ok_or_else(|| MixedSignalError::InvalidBridge {
                    detail: format!(
                        "flow probe `{}` has no simultaneous solver current in module `{}`",
                        probe.spelling(),
                        canonical_ir.mir.module_name
                    ),
                })?;
            let current = analog
                .branch_current_index(usize::from(unknown.id))
                .filter(|index| *index != 0)
                .ok_or_else(|| MixedSignalError::InvalidBridge {
                    detail: format!(
                        "flow probe `{}` has no solver-current mapping",
                        probe.spelling()
                    ),
                })?;
            Ok(AnalogProbeWiring::Solution {
                positive: current,
                negative: 0,
                scale: if unknown.pos_node == pos && unknown.neg_node == neg {
                    1.0
                } else {
                    -1.0
                },
            })
        })
        .collect()
}

/// The matrix row a circuit-node id occupies, or `None` for ground.
#[inline]
fn matrix_row(node: usize) -> Option<usize> {
    node.checked_sub(1)
}

/// The voltage a circuit-node id holds in a solution vector.
///
/// Ground is zero by definition and has no entry, exactly as
/// `VerilogADevice::solution_value` reads it.
#[inline]
fn node_voltage(values: &[f64], node: usize) -> f64 {
    match matrix_row(node) {
        Some(row) => values.get(row).copied().unwrap_or(0.0),
        None => 0.0,
    }
}

/// A time in seconds with an SI prefix and at most six decimals: `10.0003 ns`.
fn si_seconds(seconds: f64) -> String {
    let (scale, unit) = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
    ]
    .into_iter()
    .find(|(scale, _)| seconds.abs() >= *scale * (1.0 - 1e-12))
    .unwrap_or((1e-15, "fs"));
    let text = format!("{:.6}", seconds / scale);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text} {unit}")
}

fn analog_error(error: impl fmt::Display) -> MixedSignalError {
    MixedSignalError::Analog {
        detail: error.to_string(),
    }
}

/// How one stamping path words the analog half's refusal.
///
/// The same stamping code serves the Newton loop and the accepted-point
/// evaluation, and the two cannot answer the same way: only the first has an
/// iterate to reject. The entry the caller picks carries the answer, rather
/// than the stamp inferring it from state it does not have.
pub(super) type AnalogRefusal = fn(&rspice_veriloga::vm::VmError) -> MixedSignalError;

/// Classify the analog half's refusal at an ACCEPTED point.
///
/// Nothing here is speculative: the solver has settled on this solution, so a
/// refusal is the run's however numeric it looks.
pub(super) fn analog_accepted_error(error: &rspice_veriloga::vm::VmError) -> MixedSignalError {
    match error {
        rspice_veriloga::vm::VmError::Aborted => MixedSignalError::Aborted,
        other => analog_error(other),
    }
}

/// Classify the analog half's refusal at a Newton TRIAL evaluation.
///
/// A mixed module's continuous equations are the same Verilog-A the plain
/// analog route runs, so a `ln()` that leaves its domain at an overshooting
/// iterate is the same rejectable trial here as it is there — the module is
/// well posed and the *point* is not. Nothing else changes: a structural
/// refusal, and every failure at an accepted point
/// (`analog_accepted_error` above), still ends the run where it happens.
pub(super) fn analog_trial_error(error: &rspice_veriloga::vm::VmError) -> MixedSignalError {
    match error {
        rspice_veriloga::vm::VmError::Aborted => MixedSignalError::Aborted,
        rspice_veriloga::vm::VmError::InvalidNumericResult(detail) => {
            MixedSignalError::AnalogNonFinite {
                detail: detail.clone(),
            }
        }
        other => MixedSignalError::Analog {
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED: &str = r#"
module mixed_runtime(p, n, adc, clk, q, dac);
  inout p, n;
  electrical p, n;
  input adc, clk;
  output q, dac;
  wire adc, clk, dac;
  reg q;
  initial q = 1'b0;
  always @(posedge adc or posedge clk) begin
    q <= ~q;
    #2 q <= 1'b0;
  end
  assign dac = q;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

    /// A packed read of a word holding x and z bits decodes every bit as it
    /// did before an encoded chunk kept an x bit's value bit: a known bit
    /// reads its value and an x or z bit refuses the read. The chunk's value
    /// half is the word's IEEE 1364 aval, x 1 and z 0.
    #[test]
    fn an_encoded_chunk_keeps_x_apart_from_z_and_decodes_as_before() {
        use rspice_veriloga_runtime::array_index::{PACKED_CHUNK_BITS, decode_packed_bit};
        let input = DiscreteAnalogInput {
            signal: DigitalSignalId::new(0),
            variable: 0,
            validity: 1,
            selection: Some(AnalogSelection::Bits {
                lsb: 0,
                width: 6,
                encoded: true,
            }),
            edge: None,
            event_read: false,
            signed: false,
            real: false,
            name: "v".into(),
            analog_sample: false,
            feeds_equations: true,
            read_at: Vec::new(),
        };
        // 6'b1x0z10, most significant first.
        let word = FourStateValue::from_bits_msb_first(&[
            FourStateBit::One,
            FourStateBit::Unknown,
            FourStateBit::Zero,
            FourStateBit::HighImpedance,
            FourStateBit::One,
            FourStateBit::Zero,
        ]);
        let encoded = input
            .four_state_value(&word)
            .expect("a chunk is always sampled");
        let known = 0b10_1011u32 << PACKED_CHUNK_BITS;
        assert_eq!(encoded, f64::from(0b11_0010 | known), "aval 110010");
        // The chunk before: the same known half and the x bit's value bit clear.
        let before = f64::from(0b10_0010 | known);
        for bit in 0..6 {
            assert_eq!(
                decode_packed_bit(encoded, bit),
                decode_packed_bit(before, bit),
                "bit {bit}"
            );
        }
        let decoded: Vec<_> = (0..6)
            .map(|bit| decode_packed_bit(encoded, bit).ok())
            .collect();
        assert_eq!(
            decoded,
            [Some(0.0), Some(1.0), None, Some(0.0), None, Some(1.0)]
        );
    }

    /// A cycle is the last state returned to three times after it was left;
    /// a sequence that settles, or returns fewer times, or ends somewhere new,
    /// is none.
    #[test]
    fn an_operating_point_cycle_is_three_returns_to_the_last_state() {
        let states = |codes: &[u8]| -> std::collections::VecDeque<Box<[u8]>> {
            codes.iter().map(|code| vec![*code].into()).collect()
        };
        assert_eq!(
            operating_point_cycle_span(&states(&[0, 1, 0, 1, 0, 1, 0])),
            Some((0, 3)),
            "an alternation"
        );
        assert_eq!(
            operating_point_cycle_span(&states(&[2, 0, 1, 3, 0, 1, 0, 1, 0])),
            Some((1, 3)),
            "the turn starts at the earliest retained visit to the last state"
        );
        assert_eq!(
            operating_point_cycle_span(&states(&[0, 1, 0, 1, 0])),
            None,
            "two returns are a damped step and back, twice"
        );
        assert_eq!(
            operating_point_cycle_span(&states(&[0, 1, 0, 1, 0, 1, 2])),
            None,
            "the iteration ended somewhere it had not been"
        );
        assert_eq!(operating_point_cycle_span(&states(&[0, 1])), None);
        assert_eq!(operating_point_cycle_span(&states(&[])), None);
    }

    /// Circuit nodes: `1` is the module's `p` terminal, `3` the A/D sense node,
    /// `4` the D/A output node. Both bridges are referred to ground, which is
    /// node `0` and has no matrix row.
    fn host() -> MixedSignalHost {
        let mut host =
            MixedSignalHost::compile(MIXED, None, "xmixed", &[1, 0], SchedulerLimits::default())
                .expect("mixed source compiles and starts");
        host.add_adc_bridge("adc", 0, (3, 0), 0.4, 0.6)
            .expect("A/D bridge");
        host.add_dac_bridge("dac", 0, (4, 0), 0.0, 5.0, 100.0)
            .expect("D/A bridge");
        host
    }

    /// An input a rounding past the 0.6 V upper threshold the tests' A/D
    /// bridges share. A sample exactly on a threshold has not crossed it; this
    /// one has, as a landing a root put just past its crossing has, and its
    /// crossing interpolates to within a rounding of the step's end.
    const PAST_HIGH: f64 = 0.6f64.next_up();

    fn begin(host: &mut MixedSignalHost, tick: u64) {
        host.begin_trial(
            tick as f64 * 1.0e-9,
            if tick == 0 { 0.0 } else { 1.0e-9 },
            IntegrationCoefficients::inactive(),
            tick == 0,
            false,
        )
        .expect("begin trial");
    }

    /// Settle to quiet the way a driver does — repeating Newton for as long as
    /// the boundary keeps moving — and then commit.
    fn settle_and_accept(host: &mut MixedSignalHost, voltages: &[f64]) {
        while host
            .settle_analog_bridges(voltages)
            .expect("bridges settle")
        {}
        host.accept_trial().expect("accept a quiet trial");
    }

    /// A host with one activation pending, reported with the analog time that
    /// is accepted behind it.
    ///
    /// The A/D edge at the second trial leaves [`MIXED`]'s `#2` resume behind,
    /// so the pending activation is two ticks after the tick the crossing was
    /// published into and the interval to it from the accepted point is a
    /// whole number of nanoseconds.
    fn a_pending_activation() -> (MixedSignalHost, f64, f64) {
        let mut host = host();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        begin(&mut host, 1);
        settle_and_accept(&mut host, &[0.0, 0.0, 1.0, 0.0]);
        let due = host
            .next_event_time()
            .expect("the wheel is readable")
            .expect("the A/D edge leaves its `#2` resume behind");
        (host, 1.0e-9, due)
    }

    /// Only an event body or an edge flag can feed the settled value to a
    /// contribution through the event pass. A task reaches no equation.
    #[test]
    fn only_a_settled_read_that_reaches_a_contribution_feeds_the_event_pass() {
        let steps = |analog: &str| {
            let source = format!(
                "module m(p, n);\n  inout p, n;\n  electrical p, n;\n  reg d;\n  real v;\n  \
                 initial d = 1'b0;\n  always #5 d = ~d;\n  analog begin\n    {analog}\n  \
                 end\nendmodule\n"
            );
            MixedSignalHost::compile(&source, None, "xm", &[1, 0], SchedulerLimits::default())
                .expect("mixed source compiles and starts")
                .analog_reads_discrete_after_activity()
        };
        assert!(!steps("I(p, n) <+ d * V(p, n);"));
        assert!(!steps("v = d;\n    I(p, n) <+ v * V(p, n);"));
        assert!(steps("@(posedge d) v = 2.0;\n    I(p, n) <+ v * V(p, n);"));
        assert!(steps("@(posedge d) v = d;\n    I(p, n) <+ v * V(p, n);"));
        assert!(!steps(
            "@(posedge d) $strobe(\"d=%d\", d);\n    I(p, n) <+ V(p, n);"
        ));
        assert!(!steps("@(posedge d) v = d;\n    I(p, n) <+ V(p, n);"));
    }

    /// Which writes of a process-owned real restart the analog integration:
    /// one that changes the value, when the equations read it, through a
    /// contribution or an assignment that feeds one. A value only a task
    /// reads, or that only a dead assignment copies, moves nothing the
    /// integrator holds, and a write of the value already held moves nothing
    /// at all.
    #[test]
    fn only_a_changed_value_the_equations_read_restarts_integration() {
        let restarts = |write: &str, analog: &str| {
            let source = format!(
                "module m(p, n);\n  inout p, n;\n  electrical p, n;\n  real x, v;\n  \
                 initial x = 0.0;\n  always #5 x = {write};\n  analog begin\n    {analog}\n  \
                 end\nendmodule\n"
            );
            let mut host =
                MixedSignalHost::compile(&source, None, "xm", &[1, 0], SchedulerLimits::default())
                    .expect("mixed source compiles and starts");
            let mut reported = Vec::new();
            for tick in 0..=5 {
                begin(&mut host, tick);
                while host
                    .settle_analog_bridges(&[0.0; 2])
                    .expect("bridges settle")
                {}
                reported.push(host.candidate_discontinuity());
                host.accept_trial().expect("accept a quiet trial");
            }
            assert!(
                !reported[1..5].contains(&true),
                "no point between the writes is a discontinuity: {reported:?}"
            );
            reported[5]
        };
        let step = "x + 1.0";
        assert!(restarts(step, "I(p, n) <+ x * V(p, n);"));
        assert!(restarts(step, "v = x;\n    I(p, n) <+ v * V(p, n);"));
        assert!(!restarts(
            step,
            "if (x > 1.0e9) $strobe(\"x=%g\", x);\n    I(p, n) <+ V(p, n);"
        ));
        assert!(!restarts(step, "v = x;\n    I(p, n) <+ V(p, n);"));
        assert!(!restarts(step, "I(p, n) <+ V(p, n);"));
        assert!(!restarts("0.0", "I(p, n) <+ x * V(p, n);"));
    }

    /// The missed-breakpoint refusal is kept for an activation the stepper had
    /// a legal interval to, and only for that one.
    ///
    /// A mixed module's next activation is one of the stepper's own landing
    /// targets, so no engine path steps past a reachable one. That is the
    /// point — and it also means the refusal can no longer be provoked from a
    /// deck, which is how a guard rots into one that fires on the wrong side.
    /// Both sides of the line are therefore pinned from the module's own
    /// interface: an activation a whole floor or more after the accepted time
    /// is a lost breakpoint, and the same activation under a floor wider than
    /// the interval to it is not a fault at all — no analog time exists between
    /// the accepted point and it.
    #[test]
    fn only_an_activation_with_an_interval_to_it_is_a_missed_breakpoint() {
        let (mut host, accepted, due) = a_pending_activation();
        let interval = due - accepted;
        assert!(
            interval > 0.0,
            "the pending activation must be ahead of the accepted point, \
             {due:e}s against {accepted:e}s"
        );
        let past = due + 1.0e-9;

        host.set_analog_step_floor(interval * 0.5);
        let error = host
            .begin_trial(
                past,
                past - accepted,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .expect_err("a trial past a reachable activation is a lost breakpoint");
        assert!(
            matches!(
                error,
                MixedSignalError::MissedDigitalBreakpoint {
                    scheduled_seconds,
                    ..
                } if scheduled_seconds == due
            ),
            "the refusal must name the activation that was stepped over, got {error}"
        );

        let (mut host, accepted, due) = a_pending_activation();
        let past = due + 1.0e-9;
        host.set_analog_step_floor((due - accepted) * 2.0);
        host.begin_trial(
            past,
            past - accepted,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .expect("an activation no analog step can reach is landed, not refused");
        host.reject_trial().expect("the trial rolls back");
    }

    #[test]
    fn runtime_delays_and_clock_queries_retain_physical_activation_and_roll_back() {
        let source = "module clocked(p,adc); inout p; electrical p; input adc; wire adc;
            real absolute, reported; reg ok, unrelated;
            initial begin absolute=0.0; reported=0.0; ok=0; unrelated=0; #1 unrelated=1; end
            always @(posedge adc) begin
                absolute=$abstime; reported=$realtime; ok=($time==1 && $stime==1);
                #(adc & 1'bx) reported=reported+$realtime;
                #($realtime/2.0) absolute=$abstime;
            end
            analog I(p)<+(absolute*1e9+reported+ok)/1000.0;
            endmodule";
        let mut host =
            MixedSignalHost::compile(source, None, "clock", &[1], SchedulerLimits::default())
                .unwrap();
        host.add_adc_bridge("adc", 0, (2, 0), 0.4, 0.6).unwrap();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0, 0.0]);
        let stamp = |host: &mut MixedSignalHost| {
            while host.settle_analog_bridges(&[0.0, PAST_HIGH]).unwrap() {}
            let mut rhs = 0.0;
            host.stamp(
                &[0.0, PAST_HIGH],
                |_, _, _| {},
                |row, value| {
                    if row == 0 {
                        rhs += value;
                    }
                },
            )
            .unwrap();
            rhs
        };
        // This crossing reports tick 1 while its physical time is 0.65 ns.
        // X delay becomes inactive-region zero; the following real delay rounds
        // 0.5 module units to one tick. The independent tick-1 timer stays queued.
        // What the crossing's process writes acts from the first instant after
        // it, so the crossing's own timepoint still solves the left limit.
        for reject in [true, false] {
            host.begin_trial(
                0.65e-9,
                0.65e-9,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .unwrap();
            assert!(stamp(&mut host).abs() < 1e-12);
            assert_eq!(host.read_digital("unrelated").unwrap(), "0");
            assert!((host.next_event_time().unwrap().unwrap() - 1e-9).abs() < 1e-20);
            if reject {
                host.reject_trial().unwrap();
                assert_eq!(host.read_digital("ok").unwrap(), "0");
                assert_eq!(host.read_digital("adc").unwrap(), "0");
            } else {
                host.accept_trial().unwrap();
            }
        }
        let checkpoint = host.checkpoint().unwrap();
        // The next trial is the one whose analog lanes take the writes, so it
        // is the one a rejection must restore them from.
        for reject in [true, false] {
            begin(&mut host, 1);
            assert!((stamp(&mut host) + 3.65e-3).abs() < 1e-12);
            assert_eq!(host.read_digital("unrelated").unwrap(), "1");
            if reject {
                host.reject_trial().unwrap();
                assert_eq!(
                    host.analog.checkpoint_state().unwrap(),
                    checkpoint.analog_checkpoint
                );
            } else {
                host.accept_trial().unwrap();
            }
        }
        // The `#($realtime/2.0)` resume writes `absolute` at tick 2, and the
        // analog equations read it from the timepoint after.
        begin(&mut host, 2);
        assert!((stamp(&mut host) + 3.65e-3).abs() < 1e-12);
        host.accept_trial().unwrap();
        begin(&mut host, 3);
        assert!((stamp(&mut host) + 5e-3).abs() < 1e-12);
        host.accept_trial().unwrap();
        // Restoring accepted state must also discard the later activation clock.
        host.restore(&checkpoint).unwrap();
        for tick in 1..=2 {
            begin(&mut host, tick);
            settle_and_accept(&mut host, &[0.0, PAST_HIGH]);
        }
        begin(&mut host, 3);
        assert!((stamp(&mut host) + 5e-3).abs() < 1e-12);
        host.accept_trial().unwrap();
    }

    #[test]
    fn delayed_nonblocking_updates_survive_mixed_rejection_and_checkpoint() {
        let source = "module timed(p,adc); inout p; electrical p; input adc; wire adc;
            real held; reg issued, independent;
            initial begin held=0.0; issued=0; independent=0; independent<=#1 1; end
            always @(posedge adc) begin
                held <= #($realtime/2.0) $abstime;
                issued=1;
            end
            analog I(p)<+held*1e6+issued*1e-3;
            endmodule";
        let mut host =
            MixedSignalHost::compile(source, None, "nba", &[1], SchedulerLimits::default())
                .unwrap();
        host.add_adc_bridge("adc", 0, (2, 0), 0.4, 0.6).unwrap();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0, 0.0]);
        let stamp = |host: &mut MixedSignalHost| {
            while host.settle_analog_bridges(&[0.0, PAST_HIGH]).unwrap() {}
            let mut rhs = 0.0;
            host.stamp(
                &[0.0, PAST_HIGH],
                |_, _, _| {},
                |row, value| {
                    if row == 0 {
                        rhs += value;
                    }
                },
            )
            .unwrap();
            rhs
        };
        for reject in [true, false] {
            host.begin_trial(
                0.65e-9,
                0.65e-9,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .unwrap();
            // The crossing's own timepoint solves the left limit: what its
            // process writes acts from the first instant after it.
            assert!(
                stamp(&mut host).abs() < 1e-12,
                "the crossing's own timepoint reads what stood before it"
            );
            assert_eq!(host.read_digital("issued").unwrap(), "1");
            assert_eq!(
                host.read_digital("independent").unwrap(),
                "0",
                "unrelated tick-1 NBA stays queued"
            );
            assert!((host.next_event_time().unwrap().unwrap() - 1e-9).abs() < 1e-20);
            if reject {
                host.reject_trial().unwrap();
                assert_eq!(host.read_digital("issued").unwrap(), "0");
            } else {
                host.accept_trial().unwrap();
            }
        }
        let checkpoint = host.checkpoint().unwrap();
        for replay in 0..2 {
            if replay == 1 {
                host.restore(&checkpoint).unwrap();
            }
            // The analog lanes take `issued` here, so a rejection here is the
            // one that must put them back.
            for reject in [true, false] {
                begin(&mut host, 1);
                assert!(
                    (stamp(&mut host) + 1e-3).abs() < 1e-12,
                    "continuation ran at the crossing, held value waits"
                );
                assert_eq!(host.read_digital("independent").unwrap(), "1");
                if reject {
                    host.reject_trial().unwrap();
                    assert_eq!(
                        host.analog.checkpoint_state().unwrap(),
                        checkpoint.analog_checkpoint
                    );
                } else {
                    host.accept_trial().unwrap();
                }
            }
            assert!((host.next_event_time().unwrap().unwrap() - 2e-9).abs() < 1e-20);
            // The update is delivered at 2 ns and read from the timepoint
            // after, so a rejection at 2 ns must keep it pending and one at
            // 3 ns must take it out of the analog lanes again.
            for reject in [true, false] {
                begin(&mut host, 2);
                assert!((stamp(&mut host) + 1e-3).abs() < 1e-12);
                if reject {
                    host.reject_trial().unwrap();
                } else {
                    host.accept_trial().unwrap();
                }
            }
            assert!(host.next_event_time().unwrap().is_none());
            let delivered = host.checkpoint().unwrap();
            for reject in [true, false] {
                begin(&mut host, 3);
                assert!(
                    (stamp(&mut host) + 1.65e-3).abs() < 1e-12,
                    "delivered RHS keeps the captured 0.65 ns physical time"
                );
                if reject {
                    host.reject_trial().unwrap();
                    assert_eq!(
                        host.analog.checkpoint_state().unwrap(),
                        delivered.analog_checkpoint
                    );
                } else {
                    host.accept_trial().unwrap();
                }
            }
        }
    }

    #[test]
    fn computed_event_expressions_and_direct_captures_survive_mixed_rejection_and_checkpoint() {
        let source = "module events(p,arm,adc); inout p; electrical p;
            input arm,adc; wire arm,adc; real held,initial_held; reg requested,independent;
            initial begin
              held=0.0; initial_held=0.0; requested=0; independent=0;
              initial_held <= @(posedge adc) 0.25e-9;
              independent <= #2 1;
            end
            always @(posedge arm) begin held <= @(posedge adc) $abstime; requested=1; end
            analog I(p)<+(held+initial_held)*1e6+requested*1e-3;
            endmodule";
        for computed in [false, true] {
            let source = if computed {
                source
                    .replace("posedge arm", "posedge (arm & ($abstime > 0.5e-9))")
                    .replace("posedge adc", "posedge (adc & ($abstime > 1e-9))")
            } else {
                source.to_string()
            };
            let mut host =
                MixedSignalHost::compile(&source, None, "events", &[1], SchedulerLimits::default())
                    .unwrap();
            host.add_adc_bridge("arm", 0, (2, 0), 0.4, 0.6).unwrap();
            host.add_adc_bridge("adc", 0, (3, 0), 0.4, 0.6).unwrap();
            begin(&mut host, 0);
            settle_and_accept(&mut host, &[0.0, 0.0, 0.0]);
            let stamp = |host: &mut MixedSignalHost, adc: f64| {
                let voltages = [0.0, PAST_HIGH, adc];
                while host.settle_analog_bridges(&voltages).unwrap() {}
                let mut rhs = 0.0;
                host.stamp(
                    &voltages,
                    |_, _, _| {},
                    |row, value| {
                        if row == 0 {
                            rhs += value;
                        }
                    },
                )
                .unwrap();
                rhs
            };
            for reject in [true, false] {
                host.begin_trial(
                    0.65e-9,
                    0.65e-9,
                    IntegrationCoefficients::inactive(),
                    false,
                    false,
                )
                .unwrap();
                // `requested` acts from the first instant after the edge that
                // wrote it, so the edge's own timepoint solves the left limit.
                assert!(stamp(&mut host, 0.0).abs() < 1e-12);
                assert_eq!(
                    host.read_digital("requested").unwrap(),
                    "1",
                    "event capture must not suspend its creator"
                );
                if reject {
                    host.reject_trial().unwrap();
                    assert_eq!(host.read_digital("requested").unwrap(), "0");
                } else {
                    host.accept_trial().unwrap();
                }
            }
            let checkpoint = host.checkpoint().unwrap();
            for replay in 0..2 {
                if replay == 1 {
                    host.restore(&checkpoint).unwrap();
                }
                // The analog lanes take `requested` here, and the captures the
                // `adc` edge completes here act from the timepoint after it.
                for reject in [true, false] {
                    host.begin_trial(
                        1.65e-9,
                        1e-9,
                        IntegrationCoefficients::inactive(),
                        false,
                        false,
                    )
                    .unwrap();
                    assert!((stamp(&mut host, PAST_HIGH) + 1e-3).abs() < 1e-12);
                    assert_eq!(
                        host.read_digital("independent").unwrap(),
                        "0",
                        "physical event must not drain the unrelated tick-2 timer"
                    );
                    if reject {
                        host.reject_trial().unwrap();
                        assert_eq!(
                            host.analog.checkpoint_state().unwrap(),
                            checkpoint.analog_checkpoint
                        );
                    } else {
                        host.accept_trial().unwrap();
                    }
                }
                assert!((host.next_event_time().unwrap().unwrap() - 2e-9).abs() < 1e-20);
                let captured = host.checkpoint().unwrap();
                for reject in [true, false] {
                    host.begin_trial(
                        2e-9,
                        0.35e-9,
                        IntegrationCoefficients::inactive(),
                        false,
                        false,
                    )
                    .unwrap();
                    assert!(
                        (stamp(&mut host, PAST_HIGH) + 1.9e-3).abs() < 1e-12,
                        "both captures retain their original real RHS"
                    );
                    assert_eq!(host.read_digital("independent").unwrap(), "1");
                    if reject {
                        host.reject_trial().unwrap();
                        assert_eq!(
                            host.analog.checkpoint_state().unwrap(),
                            captured.analog_checkpoint
                        );
                    } else {
                        host.accept_trial().unwrap();
                    }
                }
                assert!(host.next_event_time().unwrap().is_none());
            }
        }
    }

    #[test]
    fn repeat_controls_restore_partial_counts_on_mixed_rejection_and_checkpoint() {
        let source = "module repeated(p,arm,adc); inout p; electrical p;
            input arm,adc; wire arm,adc; real held,initial_held,blocking_held; reg requested,done,independent;
            initial begin
              held=0.0; initial_held=0.0; blocking_held=0.0; requested=0; done=0; independent=0;
              initial_held <= repeat (2) @(posedge adc) 0.25e-9;
              independent <= #2 1;
            end
            always @(posedge arm) begin
              held <= repeat (2) @(posedge adc) $abstime; requested=1;
              blocking_held = repeat (2) @(posedge adc) $abstime; done=1;
            end
            analog I(p)<+(held+initial_held+blocking_held)*1e6+requested*1e-3;
            endmodule";
        for computed in [false, true] {
            let source = if computed {
                source.replace("posedge adc", "posedge (adc & ($abstime > 1e-9))")
            } else {
                source.to_string()
            };
            let mut host = MixedSignalHost::compile(
                &source,
                None,
                "repeated",
                &[1],
                SchedulerLimits::default(),
            )
            .unwrap();
            host.add_adc_bridge("arm", 0, (2, 0), 0.4, 0.6).unwrap();
            host.add_adc_bridge("adc", 0, (3, 0), 0.4, 0.6).unwrap();
            begin(&mut host, 0);
            settle_and_accept(&mut host, &[0.0, 0.0, 0.0]);
            let stamp = |host: &mut MixedSignalHost, adc: f64| {
                let voltages = [0.0, PAST_HIGH, adc];
                while host.settle_analog_bridges(&voltages).unwrap() {}
                let mut rhs = 0.0;
                host.stamp(
                    &voltages,
                    |_, _, _| {},
                    |row, value| {
                        if row == 0 {
                            rhs += value;
                        }
                    },
                )
                .unwrap();
                rhs
            };
            host.begin_trial(
                0.65e-9,
                0.65e-9,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .unwrap();
            // `requested` acts from the first instant after the edge that
            // wrote it, so the edge's own timepoint solves the left limit.
            assert!(stamp(&mut host, 0.0).abs() < 1e-12);
            host.accept_trial().unwrap();
            // The first occurrence changes only the pending count, and this is
            // the trial whose analog lanes take `requested`. Rejection must
            // restore both without discarding the captured RHS or baseline.
            let armed = host.checkpoint().unwrap();
            for reject in [true, false] {
                host.begin_trial(
                    1.15e-9,
                    0.5e-9,
                    IntegrationCoefficients::inactive(),
                    false,
                    false,
                )
                .unwrap();
                assert!((stamp(&mut host, PAST_HIGH) + 1e-3).abs() < 1e-12);
                assert_eq!(host.read_digital("done").unwrap(), "0");
                if reject {
                    host.reject_trial().unwrap();
                    assert_eq!(
                        host.analog.checkpoint_state().unwrap(),
                        armed.analog_checkpoint
                    );
                } else {
                    host.accept_trial().unwrap();
                }
            }
            let checkpoint = host.checkpoint().unwrap();
            for replay in 0..2 {
                if replay == 1 {
                    host.restore(&checkpoint).unwrap();
                }
                host.begin_trial(
                    1.35e-9,
                    0.2e-9,
                    IntegrationCoefficients::inactive(),
                    false,
                    false,
                )
                .unwrap();
                assert!((stamp(&mut host, 0.0) + 1e-3).abs() < 1e-12);
                host.accept_trial().unwrap();
                // The second occurrence completes all three captures, which
                // act from the timepoint after it.
                for reject in [true, false] {
                    host.begin_trial(
                        1.65e-9,
                        0.3e-9,
                        IntegrationCoefficients::inactive(),
                        false,
                        false,
                    )
                    .unwrap();
                    assert!((stamp(&mut host, PAST_HIGH) + 1e-3).abs() < 1e-12);
                    assert_eq!(host.read_digital("done").unwrap(), "1");
                    assert_eq!(host.read_digital("independent").unwrap(), "0");
                    if reject {
                        host.reject_trial().unwrap();
                    } else {
                        host.accept_trial().unwrap();
                    }
                }
                assert!((host.next_event_time().unwrap().unwrap() - 2e-9).abs() < 1e-20);
                let captured = host.checkpoint().unwrap();
                for reject in [true, false] {
                    host.begin_trial(
                        2e-9,
                        0.35e-9,
                        IntegrationCoefficients::inactive(),
                        false,
                        false,
                    )
                    .unwrap();
                    assert!((stamp(&mut host, PAST_HIGH) + 2.55e-3).abs() < 1e-12);
                    assert_eq!(host.read_digital("independent").unwrap(), "1");
                    if reject {
                        host.reject_trial().unwrap();
                        assert_eq!(
                            host.analog.checkpoint_state().unwrap(),
                            captured.analog_checkpoint
                        );
                    } else {
                        host.accept_trial().unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn analog_array_reads_reject_invalid_indices_without_guessing_a_sample() {
        for (index, detail) in [
            ("-1", "outside the declared bounds"),
            ("2'bxz", "contains X/Z"),
            ("96'h10000000000000000", "outside the signed 64-bit range"),
        ] {
            let source = format!(
                "module arrays(p); inout p; electrical p; real values[0:1],sample; \
                 reg signed [95:0] index={index}; \
                 analog begin values[0]=V(p); values[1]=2*V(p); I(p)<+V(p)/1000; end \
                 initial sample=values[index]; endmodule"
            );
            let mut host =
                MixedSignalHost::compile(&source, None, "x", &[1], SchedulerLimits::default())
                    .unwrap();
            let error = host
                .begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
                .and_then(|_| {
                    while host.settle_analog_bridges(&[1.0])? {}
                    Ok(())
                })
                .unwrap_err();
            assert!(error.to_string().contains(detail), "{index}: {error}");
        }
    }

    #[test]
    fn discrete_analog_inputs_restore_on_rejection_and_checkpoint() {
        let source = r#"
module shared(p);
 inout p; electrical p;
 real state[4:3]='{9,0.25}; integer bias[2:1]='{32'bx,-2}; reg [4:0] packed[-1:-2]='{5'bz,17};
 real observed[-2:-1], sample; integer codes[2:1], index;
 reg sample_ok;
 initial begin
   index=3; state[index]<=#1 1.25;
   index=-2; sample=observed[index];
   sample_ok=(sample==0.25) && (codes[1]<0) && (codes[2]==5);
   #1 bias[1]=-3; packed[-2]=18; index=-1;
   @(state[3]) #1 sample=observed[index];
   sample_ok=(sample==-1.25) && (observed[-1.5]==1.25) && (state[4]==9);
 end
 analog begin
   observed[-2]=state[3]; observed[-1]=-state[3];
   codes[1]=-3; codes[2]=5;
   I(p)<+state[3]+bias[1]+packed[-2]-15;
 end
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "x", &[1], SchedulerLimits::default()).unwrap();
        let stamp = |host: &mut MixedSignalHost| {
            while host.settle_analog_bridges(&[0.0]).unwrap() {}
            let mut rhs = 0.0;
            host.stamp(&[0.0], |_, _, _| {}, |_, value| rhs += value)
                .unwrap();
            rhs
        };
        begin(&mut host, 0);
        assert_eq!(stamp(&mut host), -0.25);
        assert_eq!(host.read_digital("sample_ok").unwrap(), "1");
        host.accept_trial().unwrap();
        // The writes at 1 ns act from the first instant after it: that
        // timepoint solves the left limit, and the next one takes them. The
        // process samples `observed` a tick later for the same reason.
        begin(&mut host, 1);
        assert_eq!(stamp(&mut host), -0.25);
        host.accept_trial().unwrap();
        let checkpoint = host.checkpoint().unwrap();
        begin(&mut host, 2);
        assert_eq!(stamp(&mut host), -1.25);
        assert_eq!(host.read_digital("sample_ok").unwrap(), "1");
        host.reject_trial().unwrap();
        assert_eq!(
            host.analog.discrete_state_value(
                host.discrete_inputs
                    .iter()
                    .find(|input| input.name == "state[3]")
                    .unwrap()
                    .variable
            ),
            Some(0.25)
        );
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            checkpoint.analog_checkpoint
        );
        begin(&mut host, 2);
        assert_eq!(stamp(&mut host), -1.25);
        assert_eq!(host.read_digital("sample_ok").unwrap(), "1");
        host.accept_trial().unwrap();
        host.restore(&checkpoint).unwrap();
        begin(&mut host, 2);
        assert_eq!(stamp(&mut host), -1.25);
        assert_eq!(host.read_digital("sample_ok").unwrap(), "1");
    }

    #[test]
    fn packed_discrete_analog_views_preserve_selected_validity_and_rollback() {
        let source = r#"
module selection(p); inout p; electrical p;
 reg [95:0] data[-1:0]; reg [0:95] ascending; reg signed [63:0] wide;
 integer index, signed_code; reg enabled, bad; real observed;
 initial begin
   data[-1]=96'bx; data[-1][3:0]=4'b1010;
   ascending=96'bz; ascending[0:3]=4'b1011;
   wide=64'bx; wide[3:0]=4'b1110;
   signed_code=-1; index=-1; enabled=1; bad=0;
 end
 analog begin
   if (enabled) observed=data[index][3:0]+ascending[0:3]+wide[3:0]+signed_code[3:0]+wide[1.5];
   else observed=7;
   I(p)<+observed;
   if (bad) I(p)<+data[index][99:96];
 end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions {
            enable_ams: true,
            ..Default::default()
        });
        let runtime = compiler.compile_runtime(source, None).unwrap();
        let encoded = serde_json::to_vec(&runtime.canonical_ir).unwrap();
        let artifact: rspice_veriloga::canonical_ir::CanonicalIrArtifact =
            serde_json::from_slice(&encoded).unwrap();
        artifact.validate().unwrap();
        let mut malformed = artifact.clone();
        malformed.hir.discrete_selections[0].width = 32;
        assert!(
            malformed
                .hir
                .validate()
                .unwrap_err()
                .iter()
                .any(|error| error.message.contains("1..31 bits"))
        );
        let mut malformed = artifact.clone();
        malformed.hir.discrete_selections[0].signal = "missing".into();
        let diagnostics = malformed.validate().unwrap_err();
        assert!(
            diagnostics
                .iter()
                .any(|error| error.message.contains("packed discrete selections")),
            "{diagnostics:?}"
        );
        // Matching the binding restores HIR consistency, but the referenced
        // digital signal still must exist in the complete artifact.
        malformed
            .hir
            .discrete_bindings
            .insert(malformed.hir.discrete_selections[0].value, "missing".into());
        malformed.hir.validate().unwrap();
        let diagnostics = malformed.validate().unwrap_err();
        assert!(
            diagnostics
                .iter()
                .any(|error| error.message == "analog input 'missing' has no digital signal"),
            "{diagnostics:?}"
        );
        let mut host = MixedSignalHost::from_compiled(
            "x",
            Arc::new(runtime.model),
            &artifact,
            &[1],
            SchedulerLimits::default(),
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
        host.begin_analog_analysis(2).unwrap();
        host.start_digital_execution().unwrap();
        let stamp = |host: &mut MixedSignalHost| {
            while host.settle_analog_bridges(&[0.0]).unwrap() {}
            let mut rhs = 0.0;
            host.stamp(&[0.0], |_, _, _| {}, |_, value| rhs += value)
                .map(|_| rhs)
        };
        begin(&mut host, 0);
        assert_eq!(stamp(&mut host).unwrap(), -51.0);
        host.accept_trial().unwrap();
        let checkpoint = host.checkpoint().unwrap();
        // A forced value acts from the first instant after the trial that
        // forced it: that trial solves the left limit, and the next one reads
        // it. Returns the accepted state the reading trial opens from.
        let force = |host: &mut MixedSignalHost, tick: u64, drives: &[(&str, &str)]| {
            begin(host, tick);
            host.force_digital(drives).unwrap();
            stamp(host).unwrap();
            host.accept_trial().unwrap();
            let forced = host.checkpoint().unwrap();
            begin(host, tick + 1);
            forced
        };
        // Unselected bits and an unselected array cell may remain unavailable.
        let known_low = format!("{}1010", "z".repeat(92));
        force(&mut host, 1, &[("data[-1]", &known_low)]);
        assert_eq!(stamp(&mut host).unwrap(), -51.0);
        // Changing a selected known zero into X must fail the read that takes
        // it rather than reuse the stamp cached for the known value.
        let selected_x = format!("{}101x", "z".repeat(92));
        host.accept_trial().unwrap();
        let forced = force(&mut host, 3, &[("data[-1]", &selected_x)]);
        let error = stamp(&mut host).unwrap_err();
        assert!(
            error.to_string().contains("analog read of discrete input"),
            "{error}"
        );
        if host.trial_active() {
            host.reject_trial().unwrap();
        }
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            forced.analog_checkpoint
        );
        host.restore(&checkpoint).unwrap();
        force(
            &mut host,
            1,
            &[("index", &"0".repeat(32)), ("enabled", "0")],
        );
        assert_eq!(stamp(&mut host).unwrap(), -7.0);
        host.accept_trial().unwrap();
        force(&mut host, 3, &[("enabled", "1")]);
        assert!(
            stamp(&mut host).is_err(),
            "selected unknown neighbor must fail"
        );
        if host.trial_active() {
            host.reject_trial().unwrap();
        }
        host.restore(&checkpoint).unwrap();
        force(&mut host, 1, &[("bad", "1")]);
        assert!(
            stamp(&mut host).is_err(),
            "selected out-of-range bits must fail"
        );
        if host.trial_active() {
            host.reject_trial().unwrap();
        }
        host.restore(&checkpoint).unwrap();
        begin(&mut host, 1);
        assert_eq!(stamp(&mut host).unwrap(), -51.0);
        host.accept_trial().unwrap();
    }

    #[test]
    fn dynamic_packed_analog_views_preserve_selected_bits_and_rollback() {
        let source = r#"
module dynamic_view(p); inout p; electrical p;
 reg [95:0] data[-1:0]; reg [0:95] ascending;
 integer word, selector; reg enabled;
 initial begin
   word=-1; selector=14; enabled=1;
   data[-1]=96'bx; data[-1][14]=1; data[-1][15]=0;
   ascending=96'bz; ascending[14]=1; ascending[15]=1;
 end
 analog if (enabled) I(p)<+data[word][selector]+ascending[selector]; else I(p)<+7;
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "x", &[1], SchedulerLimits::default()).unwrap();
        let stamp = |host: &mut MixedSignalHost| {
            while host.settle_analog_bridges(&[0.0]).unwrap() {}
            let mut rhs = 0.0;
            host.stamp(&[0.0], |_, _, _| {}, |_, v| rhs += v)
                .map(|_| rhs)
        };
        begin(&mut host, 0);
        assert_eq!(stamp(&mut host).unwrap(), -2.0);
        host.accept_trial().unwrap();
        let checkpoint = host.checkpoint().unwrap();
        // A forced value acts from the first instant after the trial that
        // forced it: that trial solves the left limit, and the next one reads
        // it. Returns the accepted state the reading trial opens from.
        let force = |host: &mut MixedSignalHost, tick: u64, drives: &[(&str, &str)]| {
            begin(host, tick);
            host.force_digital(drives).unwrap();
            stamp(host).unwrap();
            host.accept_trial().unwrap();
            let forced = host.checkpoint().unwrap();
            begin(host, tick + 1);
            forced
        };
        let forced = force(&mut host, 1, &[("selector", &format!("{:032b}", 15))]);
        assert_eq!(stamp(&mut host).unwrap(), -1.0);
        host.reject_trial().unwrap();
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            forced.analog_checkpoint
        );
        for (word, selector) in [(-1i32, 13), (0, 14), (-1, 96)] {
            host.restore(&checkpoint).unwrap();
            force(
                &mut host,
                1,
                &[
                    ("word", &format!("{word:032b}")),
                    ("selector", &format!("{selector:032b}")),
                    ("enabled", "0"),
                ],
            );
            assert_eq!(
                stamp(&mut host).unwrap(),
                -7.0,
                "inactive selections remain unevaluated"
            );
            host.accept_trial().unwrap();
            force(&mut host, 3, &[("enabled", "1")]);
            assert!(stamp(&mut host).is_err(), "{word}[{selector}]");
            if host.trial_active() {
                host.reject_trial().unwrap();
            }
        }
        host.restore(&checkpoint).unwrap();
        begin(&mut host, 1);
        assert_eq!(stamp(&mut host).unwrap(), -2.0);
        host.accept_trial().unwrap();
    }

    #[test]
    fn discrete_value_validity_rejects_selected_unknown_and_restores_both_lanes() {
        let source = r#"
module selection(p); inout p; electrical p;
 reg [7:0] data[0:1]; integer index; real observed; reg sampled;
 initial begin index=0; data[0]=0; #1 sampled=(observed==0); end
 analog begin observed=data[index]; I(p)<+observed; end
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "x", &[1], SchedulerLimits::default()).unwrap();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0]);
        let checkpoint = host.checkpoint().unwrap();
        let state = &checkpoint.analog_checkpoint;
        let decoded = VerilogADeviceCheckpoint::from_words(
            state.instance_name.clone(),
            state.model_name.clone(),
            state.source_digest.clone(),
            state.shape_identity.clone(),
            &state.to_words(),
        )
        .unwrap();
        assert_eq!(decoded, *state);
        let restored = checkpoint.clone();
        begin(&mut host, 1);
        while host.settle_analog_bridges(&[0.0]).unwrap() {}
        assert_eq!(host.read_digital("sampled").unwrap(), "1");
        host.force_digital(&[("data[0]", "xxxxxxxx")]).unwrap();
        while host.settle_analog_bridges(&[0.0]).unwrap() {}
        // The forced X acts from the first instant after this trial, which
        // solves the left limit; the next trial is the one that reads it.
        host.stamp(&[0.0], |_, _, _| {}, |_, _| {}).unwrap();
        host.accept_trial().unwrap();
        let checkpoint = host.checkpoint().unwrap();
        begin(&mut host, 2);
        while host.settle_analog_bridges(&[0.0]).unwrap() {}
        let error = host.stamp(&[0.0], |_, _, _| {}, |_, _| {}).unwrap_err();
        assert!(
            error.to_string().contains("analog read of discrete input"),
            "{error}"
        );
        if host.trial_active() {
            host.reject_trial().unwrap();
        }
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            checkpoint.analog_checkpoint
        );
        host.restore(&restored).unwrap();
        begin(&mut host, 1);
        while host.settle_analog_bridges(&[0.0]).unwrap() {}
        let mut rhs = 0.0;
        host.stamp(&[0.0], |_, _, _| {}, |_, value| rhs += value)
            .unwrap();
        assert_eq!(rhs, 0.0);
        assert_eq!(host.read_digital("data[0]").unwrap(), "00000000");
        host.accept_trial().unwrap();
    }

    #[test]
    fn rejected_probe_diagnostics_do_not_enter_accepted_state_or_checkpoints() {
        let mut host = host();
        let checkpoint = host.checkpoint().unwrap();
        let valid_rule = IntegrationCoefficients::backward_euler(1e-9).unwrap();
        let invalid_state = IntegrationCoefficients {
            derivative_scale: f64::NAN,
            ..valid_rule
        };
        host.begin_trial_with_integration_rules(
            1e-9,
            1e-9,
            valid_rule,
            invalid_state,
            false,
            false,
            true,
        )
        .unwrap_err();
        assert!(!host.trial_active());
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            checkpoint.analog_checkpoint
        );
        assert_eq!(host.analog_inputs.time_seconds, 0.0);
        assert_eq!(
            host.analog_inputs.integration,
            IntegrationCoefficients::inactive()
        );
        assert_eq!(
            host.analog_inputs.state_integration,
            IntegrationCoefficients::inactive()
        );
        let adc = host.read_digital("adc");
        let q = host.read_digital("q");
        let sample = |host: &mut MixedSignalHost, time, voltage| {
            host.begin_probe_trial(time, 0.0, IntegrationCoefficients::inactive(), true, false)
                .unwrap();
            while host
                .settle_analog_bridges(&[0.0, 0.0, voltage, 0.0])
                .unwrap()
            {}
            host.reject_trial().unwrap();
        };
        for _ in 0..4 {
            sample(&mut host, 0.0, 0.0);
            sample(&mut host, 0.0, 1.0);
        }
        // A later unsuccessful damping plateau must not erase observed flips.
        for _ in 0..20 {
            sample(&mut host, 0.0, 0.0);
        }
        let detail = host
            .rejected_probe_activity(host.candidate_ledger(), 0.0, 3)
            .unwrap();
        assert!(detail.contains("0 1 0 1"), "{detail}");
        assert!(detail.contains("28 rejected solver probes"), "{detail}");
        assert_eq!(host.read_digital("adc"), adc);
        assert_eq!(host.read_digital("q"), q);
        assert_eq!(host.state.accepted_time, 0.0);
        assert!(!host.state.started);
        assert!(host.state.adc_history.iter().all(|entry| entry.filled == 0));
        assert!(host.state.dac_history.iter().all(|entry| entry.filled == 0));
        assert!(host.state.digital.next_tick().is_none());
        let after_probes = host.checkpoint().unwrap();
        host.restore(&after_probes).unwrap();
        assert!(
            host.rejected_probe_activity(host.candidate_ledger(), 0.0, 3)
                .is_none()
        );

        for _ in 0..4 {
            sample(&mut host, 0.0, 0.0);
            sample(&mut host, 0.0, 1.0);
        }
        sample(&mut host, 1e-9, 0.0);
        assert!(
            host.rejected_probe_activity(host.candidate_ledger(), 0.0, 3)
                .is_none()
        );
        assert!(
            host.rejected_probe_activity(host.candidate_ledger(), 1e-9, 3)
                .is_none()
        );
        host.restore(&checkpoint).unwrap();
        for _ in 0..4 {
            sample(&mut host, 0.0, 0.0);
            sample(&mut host, 0.0, 1.0);
        }
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        assert!(
            host.rejected_probe_activity(host.candidate_ledger(), 0.0, 3)
                .is_none()
        );
    }

    #[test]
    fn reinitialization_resets_both_domains_and_retains_boundary_wiring() {
        let mut reused = host();
        begin(&mut reused, 0);
        settle_and_accept(&mut reused, &[0.0, 0.0, 1.0, 0.0]);
        assert_eq!(reused.read_digital("q").unwrap(), "1");
        assert!(reused.state.digital.next_tick().is_some());

        reused.begin_analog_analysis(2).unwrap();
        assert!(!reused.digital_started);
        assert!(!reused.state.started);
        assert_eq!(reused.state.accepted_time, 0.0);
        assert!(reused.state.digital.next_tick().is_none());
        assert!(reused.checkpoint().is_err());
        assert!(
            reused
                .begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
                .is_err()
        );
        reused.start_digital_execution().unwrap();
        assert_eq!(reused.read_digital("q").unwrap(), "0");
        assert_eq!(reused.state.bridges.adc.len(), 1);
        assert_eq!(reused.state.bridges.dac.len(), 1);
        let mut fresh = host();
        for tick in [0, 2, 3] {
            let voltages = [0.0, 0.0, if tick == 0 { 1.0 } else { 0.0 }, 0.0];
            for host in [&mut reused, &mut fresh] {
                begin(host, tick);
                settle_and_accept(host, &voltages);
            }
            for signal in ["q", "dac"] {
                assert_eq!(
                    reused.read_digital(signal).unwrap(),
                    fresh.read_digital(signal).unwrap()
                );
            }
            assert_eq!(
                reused.state.digital.next_tick(),
                fresh.state.digital.next_tick()
            );
            assert_eq!(
                reused.analog.checkpoint_state().unwrap(),
                fresh.analog.checkpoint_state().unwrap()
            );
        }
    }

    #[test]
    fn continuous_stamp_and_bridge_delta_cycles_interleave_at_one_timepoint() {
        let mut host = host();
        begin(&mut host, 0);
        assert!(!host.settle_analog_bridges(&[0.0, 1.0, 0.0, 0.0]).unwrap());
        let mut matrix = Vec::new();
        let mut rhs = Vec::new();
        host.stamp(
            &[0.0, 1.0, 0.0, 0.0],
            |row, col, value| matrix.push((row, col, value)),
            |row, value| rhs.push((row, value)),
        )
        .unwrap();
        assert!(
            matrix
                .iter()
                .any(|&(_, _, g)| (g.abs() - 0.001).abs() < 1e-15),
            "analog equation must stamp every evaluation: {matrix:?}"
        );
        host.accept_trial().unwrap();

        fn bridge_rhs(host: &mut MixedSignalHost, voltages: &[f64]) -> f64 {
            let mut rhs = 0.0;
            host.stamp(
                voltages,
                |_, _, _| {},
                |row, value| {
                    if row == 3 {
                        rhs += value;
                    }
                },
            )
            .unwrap();
            rhs
        }

        let high = [0.0, 1.0, 1.0, 0.0];
        begin(&mut host, 1);
        assert!(host.settle_analog_bridges(&high).unwrap());
        assert_eq!(host.read_digital("q").unwrap(), "1");
        assert_eq!(host.read_digital("dac").unwrap(), "1");
        // The bridge the crossing moved drives the analog solution from the
        // first instant after this timepoint: the timepoint itself is solved
        // with the level the trial opened with.
        assert_eq!(bridge_rhs(&mut host, &high), 0.0);
        while host.settle_analog_bridges(&high).unwrap() {}
        host.accept_trial().unwrap();

        begin(&mut host, 2);
        assert!(!host.settle_analog_bridges(&high).unwrap());
        assert!((bridge_rhs(&mut host, &high) - 0.05).abs() < 1e-15);
    }

    #[test]
    fn a_ground_referred_dac_bridge_leaves_the_modules_own_terminal_row_alone() {
        // The module's `p` terminal is circuit node 1, which is matrix row 0.
        // The D/A bridge is referred to ground. Ground has no row, so the
        // bridge's Thevenin conductance and its source term belong only to row
        // 3 — the bridge's own node 4. A bridge given raw matrix rows instead
        // reads its ground reference as row 0 and adds 1/100 S plus a 50 mA
        // source to the module's own equation, which is a short from the
        // module's terminal to the digital output level.
        let mut host = host();
        begin(&mut host, 0);
        host.settle_analog_bridges(&[0.0, 1.0, 1.0, 0.0]).unwrap();
        assert_eq!(
            host.read_digital("dac").unwrap(),
            "1",
            "the A/D crossing must have driven the D/A input high"
        );

        let mut matrix = Vec::new();
        let mut rhs = Vec::new();
        host.stamp(
            &[0.0, 1.0, 1.0, 0.0],
            |row, col, value| matrix.push((row, col, value)),
            |row, value| rhs.push((row, value)),
        )
        .unwrap();

        let bridge_conductance = 1.0 / 100.0;
        assert!(
            !matrix
                .iter()
                .any(|&(row, col, value)| (row == 0 || col == 0)
                    && (value.abs() - bridge_conductance).abs() < 1e-15),
            "the bridge's conductance must not reach the module's terminal row: {matrix:?}"
        );
        let row_zero_rhs: f64 = rhs
            .iter()
            .filter(|&&(row, _)| row == 0)
            .map(|&(_, value)| value)
            .sum();
        assert!(
            row_zero_rhs.abs() < 1e-15,
            "a ground-referred bridge must contribute nothing to row 0, got {row_zero_rhs}"
        );

        // And the live side is stamped exactly once, undiminished.
        let row_three_rhs: f64 = rhs
            .iter()
            .filter(|&&(row, _)| row == 3)
            .map(|&(_, value)| value)
            .sum();
        assert!((row_three_rhs - 0.05).abs() < 1e-15);
        let row_three_diagonal: f64 = matrix
            .iter()
            .filter(|&&(row, col, _)| row == 3 && col == 3)
            .map(|&(_, _, value)| value)
            .sum();
        assert!((row_three_diagonal - bridge_conductance).abs() < 1e-15);
    }

    #[test]
    fn an_off_grid_trial_time_lands_in_the_tick_it_is_inside() {
        // What an LTE-controlled transient actually offers: timepoints that
        // are nowhere near an integer nanosecond. The host used to refuse
        // every one of them.
        let mut host = host();
        host.begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
            .expect("t = 0");
        settle_and_accept(&mut host, &[0.0; 4]);

        for time in [3.7e-10, 8.1e-10, 1.4e-9, 1.93e-9, 2.0e-9] {
            host.begin_trial(
                time,
                1.0e-10,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .unwrap_or_else(|error| panic!("{time:e} s must be accepted: {error}"));
            settle_and_accept(&mut host, &[0.0; 4]);
        }
    }

    #[test]
    fn a_repeated_or_receding_timepoint_is_refused() {
        let mut host = host();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        host.begin_trial(
            1.0e-9,
            1.0e-9,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .unwrap();
        settle_and_accept(&mut host, &[0.0; 4]);

        // The same instant again would apply the integrator's advance twice.
        let error = host
            .begin_trial(
                1.0e-9,
                1.0e-9,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .expect_err("a repeat of the accepted timepoint is refused");
        assert!(matches!(error, MixedSignalError::TrialProtocol { .. }));

        let error = host
            .begin_trial(
                5.0e-10,
                1.0e-10,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .expect_err("a timepoint before the accepted one is refused");
        assert!(matches!(error, MixedSignalError::TrialProtocol { .. }));

        // A later timepoint inside the same tick is not a repeat.
        host.begin_trial(
            1.5e-9,
            5.0e-10,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .expect("a distinct later timepoint in the same tick is a real step");
    }

    #[test]
    fn an_unsettled_boundary_is_not_accepted() {
        let mut host = host();
        begin(&mut host, 0);
        let error = host
            .accept_trial()
            .expect_err("a trial whose bridges were never sampled is refused");
        assert!(matches!(error, MixedSignalError::TrialProtocol { .. }));
        host.settle_analog_bridges(&[0.0; 4]).unwrap();
        host.accept_trial().expect("a quiet boundary commits");

        // A settle that moved a D/A input still owes Newton a pass.
        begin(&mut host, 1);
        assert!(host.settle_analog_bridges(&[0.0, 0.0, 1.0, 0.0]).unwrap());
        let error = host
            .accept_trial()
            .expect_err("a moving boundary is refused");
        assert!(matches!(error, MixedSignalError::TrialProtocol { .. }));
        assert!(!host.settle_analog_bridges(&[0.0, 0.0, 1.0, 0.0]).unwrap());
        host.accept_trial().expect("the second pass is quiet");
    }

    #[test]
    fn an_ad_transition_is_dated_by_its_interpolated_crossing() {
        let mut host = host();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        // The first sample resolves the bridge net from `z` to `0`, which is a
        // transition. There is no step to interpolate inside at time zero, so
        // it is dated there.
        assert_eq!(host.last_transition_time("adc").unwrap(), Some(0.0));

        // The sense node ramps 0 V to 1 V across the nanosecond ending at
        // 1 ns, and the A/D bridge's high threshold is 0.6 V. The crossing is
        // six tenths of the way through the step, not at its end.
        host.begin_trial(
            1.0e-9,
            1.0e-9,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .unwrap();
        while host
            .settle_analog_bridges(&[0.0, 0.0, 1.0, 0.0])
            .expect("settles")
        {}
        host.accept_trial().unwrap();

        let crossing = host
            .last_transition_time("adc")
            .unwrap()
            .expect("the bridge transitioned");
        assert!(
            (crossing - 0.6e-9).abs() < 1.0e-21,
            "expected the interpolated crossing at 0.6 ns, got {crossing:e}"
        );
        assert!(
            crossing < 1.0e-9,
            "an uninterpolated sampler would have dated this at the step's end"
        );
    }

    /// Settle a trial without committing it, and report the root it asks for.
    fn boundary_root_of_trial(host: &mut MixedSignalHost, voltages: &[f64]) -> Option<f64> {
        while host
            .settle_analog_bridges(voltages)
            .expect("bridges settle")
        {}
        let target = host
            .boundary_refinement_time(1.0e-20, host.accepted_point_stepped_a_drive())
            .expect("the inspection succeeds");
        host.reject_trial().expect("a settled trial rolls back");
        target
    }

    /// A converter root's crossing is the candidate's fact: the ledger holds
    /// it across the rollback that lands the root, it decides the landing
    /// when the landed sample is past the threshold and reads the crossing to
    /// within the root's window, and an acceptance forgets it.
    #[test]
    fn a_located_crossing_is_held_across_the_rejected_step_and_decides_its_landing() {
        let (start, floor): (f64, f64) = (1.0e-4, 1.953_125e-17);
        let crossing = start + 1.0e-9;
        let landing = crossing.next_up();
        let held = HeldCrossing {
            time: crossing,
            bit: FourStateBit::One,
            threshold: 0.5,
            direction: 1.0,
            landing,
            decided_at: None,
        };
        let mut ledger = CandidateLedger::default();
        ledger.locate(3, held);
        assert!(ledger.has_pending_candidate(), "a held crossing pends");
        assert!(ledger.located_at(3, crossing.next_down()).is_none());
        assert!(ledger.located_at(3, landing.next_up()).is_none());
        assert!(ledger.located_at(2, landing).is_none());
        let located = ledger.located_at(3, landing).expect("held at its landing");
        let window = endpoint_root_window(landing, start, floor);
        for (sample, decides, why) in [
            (0.5 - 6.8e-14, false, "a rounding short has not crossed"),
            (0.5, false, "on the threshold has not crossed"),
            (0.5 + 6.8e-14, true, "a rounding past"),
            (0.5 + 1.0e-12, true, "past by 2e-21 s along the chord"),
            (0.5 - 1.0e-3, false, "a curved signal the chord overshot"),
            (
                0.5 + 1.0e-3,
                false,
                "a curved signal that crossed before the chord said",
            ),
            (-0.1, false, "a signal moving away"),
        ] {
            assert_eq!(
                located.decides(landing, start, 0.0, sample, window),
                decides,
                "{why}"
            );
        }
        // On the crossing's own instant the sample decides as anywhere else:
        // there too a chord can misplace a curved signal's crossing.
        let at_crossing = endpoint_root_window(crossing, start, floor);
        assert!(
            located.decides(crossing, start, 0.0, 0.5 + 6.8e-14, at_crossing),
            "a rounding past on the crossing's own instant"
        );
        for short in [6.8e-14, 1.0e-3] {
            assert!(
                !located.decides(crossing, start, 0.0, 0.5 - short, at_crossing),
                "a sample {short:e} short does not decide the crossing's own instant"
            );
        }
        ledger.mark_decided(3, Some(landing));
        assert!(ledger.decided(3, landing).is_some());
        assert!(
            ledger.decided(3, landing.next_up()).is_none(),
            "decided for one candidate only"
        );
        ledger.clear();
        assert!(ledger.located_at(3, landing).is_none());
        assert!(!ledger.has_pending_candidate(), "an acceptance forgets it");
    }

    /// A crossing at the accepted point, where the accepted sample sits on
    /// the threshold, decides each later candidate whose sample has left the
    /// threshold the way it was crossed, so a band a ramp's accepted point
    /// enters exactly is entered there rather than one solver floor later.
    #[test]
    fn a_crossing_at_the_accepted_point_decides_the_samples_past_it() {
        let (start, floor): (f64, f64) = (6.0e-10, 1.953_125e-17);
        let candidate = start + 4.0e-10;
        let window = endpoint_root_window(candidate, start, floor);
        for direction in [1.0, -1.0] {
            let held = HeldCrossing {
                time: start,
                bit: FourStateBit::Unknown,
                threshold: 0.3,
                direction,
                landing: candidate,
                decided_at: Some(candidate),
            };
            let mut ledger = CandidateLedger::default();
            ledger.locate(0, held);
            assert!(ledger.decided(0, candidate).is_some());
            let located = ledger
                .located_at(0, start + 2.0e-10)
                .expect("a shorter retry lies between it and the candidate");
            for (offset, decides, why) in [
                (0.2, true, "well past"),
                (1.0e-15, true, "a rounding past"),
                (0.0, false, "still on the threshold"),
                (-0.2, false, "back the other way"),
            ] {
                assert_eq!(
                    located.decides(candidate, start, 0.3, 0.3 + direction * offset, window),
                    decides,
                    "{why} ({direction})"
                );
            }
        }
    }

    /// An A/D crossing decides only at a landing strictly past its threshold.
    ///
    /// A converter root locates a crossing on a step and lands just past the
    /// chord's crossing, where the input reads 5e-10 V short of the
    /// threshold: a curved signal the chord placed early, half the root's
    /// window along it. The landing has not crossed and
    /// holds. The next step finds the crossing within a solver floor of it,
    /// the root lands a floor-sized step on, where the input is past, and the
    /// input rises once, dated inside that step. Decided at the short landing,
    /// the rise was dated at the chord's instant, before the input crossed.
    #[test]
    fn a_landing_short_of_its_threshold_holds_and_the_floor_step_past_it_rises_once() {
        let floor = 1.0e-18;
        let mut host = host();
        host.add_converter_input_root(
            0,
            "xa",
            &crate::xspice::AnalogInputThreshold {
                port: "in".into(),
                element: 0,
                low: 0.5,
                high: 0.5,
                behavior: crate::xspice::AnalogThresholdBehavior::Hysteresis,
                quiet: crate::xspice::threshold::ThresholdQuiet::default(),
            },
            true,
        )
        .expect("the converter root");
        host.set_analog_step_floor(floor);
        let root = host.state.bridges.adc.len() - 1;
        // Open a trial at `time` with the converter's input at `input`, and
        // settle it.
        let open = |host: &mut MixedSignalHost, time: f64, input: f64| {
            let step = time - host.state.accepted_time;
            host.begin_trial(
                time,
                step,
                IntegrationCoefficients::inactive(),
                time == 0.0,
                false,
            )
            .expect("begin trial");
            host.sample_converter_inputs(|_, _, _, _| Some(input))
                .expect("the input is sampled");
            while host
                .settle_analog_bridges(&[0.0; 4])
                .expect("bridges settle")
            {}
        };
        let mut rises = Vec::new();
        let mut accept = |host: &mut MixedSignalHost| {
            let before = host.state.accepted_adc_decisions[root];
            host.accept_trial().expect("accept a quiet trial");
            if before == Some(FourStateBit::Zero)
                && host.state.accepted_adc_decisions[root] == Some(FourStateBit::One)
            {
                rises.push(host.state.accepted_adc_transition_times[root]);
            }
        };
        open(&mut host, 0.0, 0.0);
        accept(&mut host);
        open(&mut host, 1.0e-9, 0.0);
        accept(&mut host);

        // The step to 2 ns crosses, and the root lands just past the chord's
        // crossing at 1.5 ns.
        open(&mut host, 2.0e-9, 1.0);
        let landing = host
            .boundary_refinement_time(floor, false)
            .expect("the inspection succeeds")
            .expect("a crossing inside the step is landed on");
        assert!(
            landing > 1.5e-9 && landing - 1.5e-9 <= 64.0 * f64::EPSILON * 1.5e-9,
            "the landing is on the crossing, past it: {landing:e}"
        );
        host.reject_trial().expect("a settled trial rolls back");

        // The landing reads short, inside the window along the chord.
        let short = 0.5 - 5.0e-10;
        let window = endpoint_root_window(landing, 1.0e-9, floor);
        assert!(5.0e-10 / short * (landing - 1.0e-9) <= window);
        open(&mut host, landing, short);
        assert!(
            host.scratch.ledger.decided(root, landing).is_none(),
            "a landing short of the threshold is not decided by the crossing"
        );
        let mut handed = false;
        host.hand_located_crossings(|_, _, _, _, crossing| handed |= crossing.is_some());
        assert!(!handed, "the converter is handed nothing, and holds");
        assert_eq!(
            host.boundary_refinement_time(floor, false).unwrap(),
            None,
            "a landing that holds asks for no other"
        );
        accept(&mut host);

        // The next step finds the crossing 5e-19 s past the landing, inside
        // the floor, and the root lands a floor-sized step on.
        open(&mut host, landing + 1.0e-10, 0.6);
        let floor_step = host
            .boundary_refinement_time(floor, false)
            .unwrap()
            .expect("the crossing ahead of the landing is landed on");
        assert_eq!(floor_step, first_landing_after(landing, floor));
        host.reject_trial().unwrap();
        open(&mut host, floor_step, 0.5 + 5.0e-10);
        assert!(
            host.scratch.ledger.decided(root, floor_step).is_some(),
            "a landing past the threshold is decided by the crossing"
        );
        accept(&mut host);
        open(&mut host, floor_step + 1.0e-10, 0.6);
        accept(&mut host);

        assert_eq!(rises.len(), 1, "one crossing, one rise: {rises:?}");
        let rise = rises[0].expect("the rise is dated");
        assert!(
            landing < rise && rise <= floor_step,
            "the rise is dated past the landing that read short, inside the floor step: \
             {rise:e} against {landing:e}..{floor_step:e}"
        );
    }

    /// A step a D/A bridge moved in carries no interior A/D root.
    ///
    /// The voltage moved because the bridge moved it, at the tick it moved on,
    /// so there is nothing for the analog solver to go back and find: the
    /// interval's own solution never passed through the threshold. Asking for
    /// one is the refinement storm — the solver rejects the step, halves it,
    /// lands on the same event again, and repeats until it reaches its floor.
    #[test]
    fn a_step_a_boundary_moved_in_has_no_interior_root() {
        let mut host = host();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        begin(&mut host, 1);
        settle_and_accept(&mut host, &[0.0; 4]);
        assert_eq!(
            host.next_event_time().expect("the wheel is readable"),
            None,
            "this interval has to start with an empty wheel to be a control"
        );

        // A rising crossing inside (1 ns, 2 ns] with no boundary moving: an
        // interior root, and the solver is asked to land on it.
        let rising = [0.0, 0.0, 1.0, 0.0];
        begin(&mut host, 2);
        let target = boundary_root_of_trial(&mut host, &rising)
            .expect("a crossing with no D/A movement is an interior root");
        assert!(
            target > 1.0e-9 && target < 2.0e-9,
            "the root must be inside the step, got {target:e}"
        );

        // The same crossing in a trial the circuit reports a D/A movement for
        // — another enrolled instance's bridge on this node — is that
        // movement's own transition, not a root inside the interval.
        begin(&mut host, 2);
        host.note_shared_digital_feedback();
        assert_eq!(
            boundary_root_of_trial(&mut host, &rising),
            None,
            "a boundary that moved inside the step leaves no interior root"
        );

        // Publish the crossing for real. `MIXED`'s edge process drives `dac`
        // from `q`, so this trial moves a D/A bridge of its own and the wheel
        // is left due at tick 4 by the `#2`.
        begin(&mut host, 2);
        settle_and_accept(&mut host, &rising);
        let resume = host
            .next_event_time()
            .expect("the wheel is readable")
            .expect("the crossing woke the edge process onto its `#2`");
        assert_eq!(
            (resume / 1.0e-9).round() as u64,
            2 + EDGE_PROCESS_DELAY_TICKS,
            "the resume must be the `#2` after the publication tick, got {resume:e}"
        );
    }

    /// The other half of the same rule: a step the discrete half moved an
    /// *analog-read variable* in carries no interior root towards the crossing
    /// that movement caused either.
    ///
    /// The feedback path here is a variable rather than a D/A bridge — this
    /// module declares no D/A bridge at all — which is exactly what a rule
    /// watching only bridge bits misses. `ca`'s own crossing is interior and
    /// stays interior: nothing digital had moved when the first iterate found
    /// it. `cb`'s is found on the re-solve `gain` caused, and interpolating it
    /// over the whole step would ask the controller to land at 1.2 ns —
    /// *before* the 1.6 ns edge that caused it, on a solution that never
    /// existed. The root the controller is given is `ca`'s, and only `ca`'s.
    #[test]
    fn a_step_a_discrete_read_moved_in_has_no_interior_root() {
        // `gain` is the analog-read discrete quantity; `ca` and `cb` are A/D
        // inputs on nodes 3 and 4. `spun` would be the control's shape — a
        // variable no analog equation reads — and is deliberately absent, so
        // every digital write here reaches the continuous problem.
        let source = r#"
module discrete_feedback(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  initial gain = 1;
  always @(posedge ca) gain = 2;
  analog I(p, n) <+ gain * V(p, n) / 1000.0;
endmodule
"#;
        let mut host = MixedSignalHost::compile(
            source,
            None,
            "xfeedback",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .expect("the feedback module compiles and starts");
        host.add_adc_bridge("ca", 0, (3, 0), 0.4, 0.6)
            .expect("the first A/D bridge");
        host.add_adc_bridge("cb", 0, (4, 0), 0.4, 0.6)
            .expect("the second A/D bridge");

        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        begin(&mut host, 1);
        settle_and_accept(&mut host, &[0.0; 4]);

        // The control: the same `cb` ramp with nothing digital moving ahead of
        // it. 0 V to 3 V across (1 ns, 2 ns] puts the 0.6 V threshold a fifth
        // of the way in, and the controller is asked to land there.
        begin(&mut host, 2);
        let control = boundary_root_of_trial(&mut host, &[0.0, 0.0, 0.0, 3.0])
            .expect("a crossing with no feedback before it is an interior root");
        assert!(
            (control - 1.2e-9).abs() < 1.0e-12,
            "the control must be the interpolated crossing at 1.2 ns, got {control:e}"
        );

        begin(&mut host, 2);
        // The first iterate: `ca` crosses six tenths of the way through the
        // step, and the process it wakes writes `gain`.
        while host
            .settle_analog_bridges(&[0.0, 0.0, 1.0, 0.0])
            .expect("bridges settle")
        {}
        // The re-solve that feedback caused, over the same interval: `cb`
        // crosses on it, and a plain interpolation would date that at 1.2 ns.
        while host
            .settle_analog_bridges(&[0.0, 0.0, 1.0, 3.0])
            .expect("bridges settle")
        {}
        let target = host
            .boundary_refinement_time(1.0e-20, host.accepted_point_stepped_a_drive())
            .expect("the inspection succeeds");
        host.reject_trial().expect("a settled trial rolls back");
        let target = target.expect("`ca`'s own crossing is still an interior root");
        assert!(
            (target - 1.6e-9).abs() < 1.0e-12,
            "the only interior root is `ca`'s own crossing at 1.6 ns, got {target:e}"
        );
        assert!(
            target > control,
            "the controller must not be sent back to the {control:e} s artefact the \
             re-solve produced, and was sent to {target:e} s"
        );
    }

    /// The same module twice: once with the analog block reading what the
    /// discrete half writes, once without.
    ///
    /// `gain` is written on `posedge ca` either way, so the discrete halves are
    /// identical and only the feedback path differs. Node 3 carries `ca`, node
    /// 4 carries `cb`.
    ///
    /// The analog block takes `gain` in an event body on the same edge: a
    /// continuous read of it would see its left limit at the edge's own
    /// timepoint and move nothing there, and an event body is the path that
    /// feeds a write back into the timepoint it was made at.
    const LANDING_FEEDBACK: &str = r#"
module landing_feedback(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  real g;
  initial gain = 1;
  always @(posedge ca) gain = 2;
  analog begin
    @(initial_step) g = gain;
    @(posedge ca) g = gain;
    I(p, n) <+ g * V(p, n) / 1000.0;
  end
endmodule
"#;

    /// [`LANDING_FEEDBACK`] with the analog block's read of `gain` deleted and
    /// nothing else changed.
    const LANDING_NO_FEEDBACK: &str = r#"
module landing_no_feedback(p, n, ca, cb);
  inout p, n;
  electrical p, n;
  input ca, cb;
  wire ca, cb;
  integer gain;
  initial gain = 1;
  always @(posedge ca) gain = 2;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

    fn landing_host(source: &str) -> MixedSignalHost {
        let mut host = MixedSignalHost::compile(
            source,
            None,
            "xlanding",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .expect("the landing module compiles and starts");
        host.add_adc_bridge("ca", 0, (3, 0), 0.4, 0.6)
            .expect("the first A/D bridge");
        host.add_adc_bridge("cb", 0, (4, 0), 0.4, 0.6)
            .expect("the second A/D bridge");
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        begin(&mut host, 1);
        settle_and_accept(&mut host, &[0.0; 4]);
        host
    }

    /// Open a trial the way every Newton evaluation does — as a probe, which
    /// [`MixedSignalHost::accept_trial`] refuses by name.
    fn begin_probe(host: &mut MixedSignalHost, tick: u64) {
        host.begin_probe_trial(
            tick as f64 * 1.0e-9,
            if tick == 0 { 0.0 } else { 1.0e-9 },
            IntegrationCoefficients::inactive(),
            tick == 0,
            false,
        )
        .expect("begin a probe trial");
    }

    /// Settle to quiet and roll the whole thing back, as a probe does.
    fn settle_and_reject(host: &mut MixedSignalHost, voltages: &[f64]) {
        while host
            .settle_analog_bridges(voltages)
            .expect("bridges settle")
        {}
        host.reject_trial().expect("a settled probe rolls back");
    }

    /// The rule of `a_step_a_discrete_read_moved_in_has_no_interior_root` seen
    /// across the boundary the engine actually re-solves over: the write is in
    /// a Newton probe the solver has already rolled back.
    ///
    /// The two standalone cases above hand one trial two iterates, so the store
    /// still shows `gain` moved when the second crossing is dated. The engine
    /// never does that. `stamp_mixed_transient_trial` opens, settles, stamps
    /// and rolls back a probe trial per Newton evaluation, and the inspection
    /// that decides the candidate opens a fresh trial from the accepted store.
    /// The write lands in one probe; the solution it moved is what the *next*
    /// evaluation solves; and the trial that dates the resulting crossing was
    /// opened after the write was undone. No reading of the store can see it.
    ///
    /// So the fact is latched per candidate instead. What that has to get right
    /// is both halves: the bridge that crossed *before* the write keeps the
    /// instant the circuit gave it and is still offered to the controller as a
    /// root, and the bridge that only appears *after* it is dated where its
    /// cause is. The third trial here asks for both at once — `ca` interior at
    /// 1.6 ns, `cb` at the endpoint — and it is the one that fails if the latch
    /// dates by position rather than by cause.
    #[test]
    fn a_crossing_a_rolled_back_probe_fed_back_into_is_dated_where_its_cause_is() {
        let mut host = landing_host(LANDING_FEEDBACK);

        // Newton probe *k* at 2 ns. `ca` reaches a rounding past its threshold
        // at the endpoint — where the refinement puts a step it is resolving a
        // root on — and the process it wakes writes `gain`. `cb` is still low: the
        // solver has not yet re-solved with what that write moved. The probe
        // then rolls back, taking the write with it.
        begin_probe(&mut host, 2);
        settle_and_reject(&mut host, &[0.0, 0.0, PAST_HIGH, 0.0]);

        // Probe *k+1* and the inspection, over the same interval: the candidate
        // carries what the write moved, so `cb` crosses on it, while the store
        // this trial opened from shows `gain = 1`. Interpolated over the whole
        // step, `cb` would date a fifth of the way in and the refinement would
        // send the controller to a root *behind* the landing it just reached —
        // the bisection ladder.
        let landed = [0.0, 0.0, PAST_HIGH, 3.0];
        begin(&mut host, 2);
        assert_eq!(
            boundary_root_of_trial(&mut host, &landed),
            None,
            "`cb` moved on what the rolled-back probe wrote, so there is no root \
             behind this landing for the controller to be sent back to"
        );

        // The other half, on the same latch: `ca` crosses a fifth short of the
        // endpoint this time, which is the circuit's own root and was published
        // before the write. It keeps its interpolated instant and is still the
        // root the controller is given — 1.6 ns, never `cb`'s 1.2 ns artefact,
        // and never the endpoint.
        begin(&mut host, 2);
        let root = boundary_root_of_trial(&mut host, &[0.0, 0.0, 1.0, 3.0])
            .expect("the crossing that happened before the write is still a root");
        assert!(
            (root - 1.6e-9).abs() < 1.0e-12,
            "the root must be `ca`'s own crossing at 1.6 ns — not the 1.2 ns \
             instant interpolating `cb` would invent, and not the endpoint a \
             positional rule would raise `ca` onto: got {root:e}"
        );

        // And the instants say the same thing: the carried crossing is dated
        // where its cause is rather than a fifth of a step ahead of it.
        begin(&mut host, 2);
        settle_and_accept(&mut host, &landed);
        let cause = host
            .last_transition_time("ca")
            .expect("`ca` is an A/D bridge")
            .expect("`ca` transitioned");
        let carried = host
            .last_transition_time("cb")
            .expect("`cb` is an A/D bridge")
            .expect("`cb` transitioned");
        assert!(
            (carried - 2.0e-9).abs() < 1.0e-21,
            "the carried crossing belongs at the endpoint its cause is on, 2 ns: \
             it was dated {carried:e} s, and interpolating it over the step would \
             have said 1.2e-9 s"
        );
        assert!(
            (cause - 2.0e-9).abs() < 1.0e-21,
            "the trial ended on `ca`'s own crossing at 2 ns, got {cause:e}"
        );
    }

    /// The control the pin above is worth nothing without: the same two trials
    /// on a module whose analog block does not read what the discrete half
    /// writes.
    ///
    /// `posedge ca` still fires and still writes `gain`, and the trial still
    /// ends on `ca`'s crossing. Nothing continuous moved, so `cb`'s crossing is
    /// the circuit's own — an interior root at 1.2 ns that the controller is
    /// sent to land on. A rule that dated `cb` at the endpoint here would be
    /// dating it by where it fell relative to the landing, and this deck has no
    /// feedback path at all for it to have fallen behind.
    #[test]
    fn a_probe_that_moved_nothing_the_analog_block_reads_leaves_the_interior_root() {
        let mut host = landing_host(LANDING_NO_FEEDBACK);

        begin_probe(&mut host, 2);
        settle_and_reject(&mut host, &[0.0, 0.0, 0.6, 0.0]);

        begin(&mut host, 2);
        let root = boundary_root_of_trial(&mut host, &[0.0, 0.0, 0.6, 3.0])
            .expect("a crossing nothing carried is an interior root");
        assert!(
            (root - 1.2e-9).abs() < 1.0e-12,
            "`cb`'s own crossing at 1.2 ns is the root, even though the trial ends \
             on `ca`'s: got {root:e}"
        );
    }

    /// The control the whole distinction rests on: the discrete half runs
    /// inside the interval and moves no boundary, while the circuit carries an
    /// analog input across a threshold.
    ///
    /// A divider, a counter or a state machine ticking is not a reason to stop
    /// interpolating. That crossing is the circuit's own, it keeps its
    /// interpolated instant and its interior root, and dating it at the
    /// endpoint instead would be a setup/hold-class error on a sampling edge —
    /// which is what gating on "the discrete half ran" rather than on "a
    /// boundary moved" would have done to it.
    #[test]
    fn a_wheel_that_moves_no_boundary_leaves_the_circuits_own_crossing_interior() {
        // `spin` schedules an activation at tick 3 that assigns a variable no
        // bridge reads. `dac` is written once, in `initial`, so the D/A
        // boundary is fixed for the whole run.
        let source = r#"
module spin(p, n, adc, dac);
  inout p, n;
  electrical p, n;
  input adc; wire adc;
  output dac; reg dac;
  reg spun;
  initial begin dac = 1'b0; spun = 1'b0; #3 spun = 1'b1; end
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "xspin", &[1, 0], SchedulerLimits::default())
                .expect("the control module compiles and starts");
        host.add_adc_bridge("adc", 0, (3, 0), 0.4, 0.6)
            .expect("A/D bridge");
        host.add_dac_bridge("dac", 0, (4, 0), 0.0, 5.0, 100.0)
            .expect("D/A bridge");

        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        let due = host
            .next_event_time()
            .expect("the wheel is readable")
            .expect("the module scheduled its tick-3 activation");
        assert_eq!(
            (due / 1.0e-9).round() as u64,
            3,
            "the control needs an activation inside the step, got {due:e}"
        );

        // One step from zero that ends ON the activation, which is where the
        // step controller has to put it: a trial ending past a scheduled
        // activation is the missed breakpoint `begin_trial` refuses. The
        // endpoint is the wheel's own instant rather than the `3.0e-9` that
        // spells it, because `3.0e-9` parses a hair below three ticks and
        // would floor into tick 2 — the activation would then not run inside
        // the step at all and this would stop being a control.
        host.begin_trial(due, due, IntegrationCoefficients::inactive(), false, false)
            .expect("the crossing step begins");
        while host
            .settle_analog_bridges(&[0.0, 0.0, 1.0, 0.0])
            .expect("bridges settle")
        {}
        // Vacuity: the discrete half has to have run inside this interval, or
        // the case says nothing about a wheel that ticks quietly.
        assert_eq!(
            host.next_event_time().expect("the wheel is readable"),
            None,
            "the tick-3 activation must run inside this trial for it to be a control"
        );
        let target = host
            .boundary_refinement_time(1.0e-20, host.accepted_point_stepped_a_drive())
            .expect("the inspection succeeds");
        host.reject_trial().expect("a settled trial rolls back");
        let target = target.expect(
            "a wheel that ticks without moving a boundary must leave the circuit's own \
             crossing an interior root",
        );
        assert!(
            target > 0.0 && target < due,
            "the root must be inside the step, got {target:e}"
        );
        // And it is the interpolated crossing, not the endpoint: 0 V to 1 V
        // across the step puts the 0.6 V threshold at 1.8 ns.
        assert!(
            (target - 1.8e-9).abs() < 1.0e-12,
            "the root must be the interpolated crossing at 1.8 ns, got {target:e}"
        );
    }

    /// A module with no schedule of its own: its D/A output moves only because
    /// the analog side moved its A/D input, which is the loop
    /// [`MAX_CONSECUTIVE_BOUNDARY_FLIPS`] exists for.
    const UNSCHEDULED_FLIP: &str = r#"
module unscheduled_flip(p, n, adc, dac);
  inout p, n;
  electrical p, n;
  input adc; wire adc;
  output dac; reg dac;
  initial dac = 1'b0;
  always @(adc) dac = ~dac;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

    /// The same boundary, moved by the module's own femtosecond-scale clock
    /// instead: one activation per tick, and the analog side takes no part.
    const SCHEDULED_FLIP: &str = r#"
module scheduled_flip(p, n, dac);
  inout p, n;
  electrical p, n;
  output dac; reg dac;
  initial dac = 1'b0;
  always #1 dac = ~dac;
  analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

    fn flip_host(source: &str, instance: &str, adc: bool) -> MixedSignalHost {
        let mut host =
            MixedSignalHost::compile(source, None, instance, &[1, 0], SchedulerLimits::default())
                .expect("the flip module compiles and starts");
        if adc {
            host.add_adc_bridge("adc", 0, (3, 0), 0.4, 0.6)
                .expect("A/D bridge");
        }
        host.add_dac_bridge("dac", 0, (4, 0), 0.0, 5.0, 100.0)
            .expect("D/A bridge");
        host
    }

    /// **The accepted-flip ceiling, kept.** A boundary that moves at every
    /// accepted timepoint with nothing scheduled to explain it is still
    /// refused at the ceiling, with the count in the message.
    ///
    /// The deck-level fixtures for cross-domain feedback all refuse at
    /// *startup*, from the rejected-probe diagnostic, so none of them reaches
    /// this path at all: an accepted-history refusal needs a loop that settles
    /// inside each timepoint and moves again at the next one. It is driven
    /// here from the module's own interface, which is the only place that
    /// shape can be produced deterministically — and it is the case the
    /// schedule exclusion had to leave alone.
    #[test]
    fn a_boundary_flip_run_refuses_a_move_no_schedule_explains() {
        let mut host = flip_host(UNSCHEDULED_FLIP, "xunscheduled", true);
        let mut refusal = None;
        for tick in 0..(u64::from(MAX_CONSECUTIVE_BOUNDARY_FLIPS) + 16) {
            begin(&mut host, tick);
            let sense = if tick % 2 == 1 { 1.0 } else { 0.0 };
            while host
                .settle_analog_bridges(&[0.0, 0.0, sense, 0.0])
                .expect("bridges settle")
            {}
            if let Err(error) = host.accept_trial() {
                refusal = Some((tick, error));
                break;
            }
        }
        let (tick, error) = refusal
            .expect("a boundary the analog side moves at every accepted timepoint must be refused");
        assert_eq!(
            host.next_event_time().expect("the wheel is readable"),
            None,
            "the module must have nothing scheduled, or the refusal proves nothing about \
             an unexplained move"
        );
        let MixedSignalError::BoundaryOscillation {
            limit,
            within_one_timepoint,
            nets,
            ..
        } = &error
        else {
            panic!("the wrong refusal at tick {tick}: {error}");
        };
        assert_eq!(*limit, MAX_CONSECUTIVE_BOUNDARY_FLIPS);
        assert!(
            !*within_one_timepoint,
            "this is the accepted-history ceiling, not the settle one: {error}"
        );
        let moves = u64::from(MAX_CONSECUTIVE_BOUNDARY_FLIPS) + 1;
        assert!(
            nets.iter()
                .any(|net| net.contains(&format!("moved {moves} times"))
                    && net.contains("driven by the module")),
            "the refusal must report the run that tripped the ceiling: {error}"
        );
    }

    /// **The schedule's own tick, not counted.** A clock that moves its D/A
    /// bridge at every accepted timepoint runs past the ceiling.
    ///
    /// One activation per tick and one accepted timepoint per activation is
    /// what a stepper does with a clock whose period is a few minimum steps,
    /// and it used to be refused here as a zero-delay loop at the 129th point
    /// — the analog side having taken no part in any of them. The vacuity
    /// guard is the move count: the boundary has to actually move at more
    /// accepted points than the ceiling for the run to say anything.
    #[test]
    fn a_boundary_flip_run_does_not_count_a_scheduled_clocks_own_tick() {
        let mut host = flip_host(SCHEDULED_FLIP, "xscheduled", false);
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        let mut previous = host.read_digital("dac").expect("dac is readable");
        let mut moves = 0_u32;
        for tick in 1..(u64::from(MAX_CONSECUTIVE_BOUNDARY_FLIPS) + 40) {
            begin(&mut host, tick);
            settle_and_accept(&mut host, &[0.0; 4]);
            let now = host.read_digital("dac").expect("dac is readable");
            if now != previous {
                moves += 1;
            }
            previous = now;
        }
        assert!(
            moves > MAX_CONSECUTIVE_BOUNDARY_FLIPS,
            "the clock has to move the boundary at more accepted timepoints than the \
             ceiling for this to be the case it is about, saw {moves}"
        );
    }

    /// Ticks of `MIXED`'s `#2`, which is what makes the published slot
    /// observable from outside the host.
    const EDGE_PROCESS_DELAY_TICKS: u64 = 2;

    /// Drive one A/D crossing inside a chosen step and report the tick its
    /// transition was published into.
    ///
    /// The tick is read back through the design rather than from a private
    /// field. `MIXED`'s `always @(posedge adc or posedge clk)` block suspends
    /// on `#2` immediately after the edge, so the resume event left behind by
    /// the settle sits exactly two ticks after the slot the transition was
    /// published into, and [`MixedSignalHost::next_event_time`] reports it in
    /// seconds. A publication that moved by a tick moves this by a tick.
    ///
    /// `previous_time` and `previous_voltage` are the accepted timepoint the
    /// crossing is interpolated back towards; `time` and `timestep` are the
    /// step it is interpolated inside. The sense node reaches 1 V, which is
    /// over the bridge's 0.6 V high threshold, so the crossing is at
    /// `time - timestep * (1.0 - 0.6) / (1.0 - previous_voltage)`.
    fn published_tick_of_one_crossing(
        previous_time: f64,
        previous_voltage: f64,
        time: f64,
        timestep: f64,
    ) -> u64 {
        let mut host = host();

        // Time zero resolves the bridge net from `z` to `0`. That is not a
        // posedge, so it wakes nothing and leaves the wheel empty — which is
        // what lets a later resume event be attributed to this crossing alone.
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);
        assert_eq!(
            host.next_event_time().expect("the wheel is readable"),
            None,
            "resolving the bridge to `0` must not have woken the edge process"
        );

        // The far end of the interval: an accepted timepoint whose sense
        // voltage is still under the high threshold, so the bridge has not
        // moved and this becomes `accepted_adc_voltages`.
        host.begin_trial(
            previous_time,
            previous_time,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .expect("begin the interval's far end");
        settle_and_accept(&mut host, &[0.0, 0.0, previous_voltage, 0.0]);
        assert_eq!(
            host.read_digital("adc").expect("the bridge net exists"),
            "0",
            "the far end of the interval must still be below the threshold"
        );

        // The step the crossing happens inside.
        host.begin_trial(
            time,
            timestep,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .expect("begin the crossing step");
        settle_and_accept(&mut host, &[0.0, 0.0, 1.0, 0.0]);
        assert_eq!(
            host.read_digital("adc").expect("the bridge net exists"),
            "1",
            "the sense node crossed the high threshold, so the bridge must read `1`"
        );

        let resume = host
            .next_event_time()
            .expect("the wheel is readable")
            .expect("the edge process suspended on its `#2`");
        let resume_tick = (resume / 1.0e-9).round() as u64;
        assert!(
            resume_tick >= EDGE_PROCESS_DELAY_TICKS,
            "a `#2` resume cannot be dated before tick {EDGE_PROCESS_DELAY_TICKS}, saw {resume:e} s"
        );
        resume_tick - EDGE_PROCESS_DELAY_TICKS
    }

    /// **Verilog-AMS LRM 2.4 section 7.3.6.1**, upper half: an A/D transition
    /// whose interpolated crossing is past the middle of its tick belongs to
    /// the *next* tick, because that is the nearest one.
    ///
    /// The trial is at 2.9 ns, so the trial's own tick — the floored one, which
    /// bounds how far the digital world may advance — is 2. The crossing is at
    /// 2.86 ns. Flooring the crossing would publish into tick 2 and is the
    /// behaviour this replaces; the nearest tick is 3.
    #[test]
    fn a_crossing_past_the_middle_of_its_tick_publishes_into_the_next_one() {
        assert_eq!(
            published_tick_of_one_crossing(2.8e-9, 0.0, 2.9e-9, 0.1e-9),
            3,
            "a crossing at 2.86 ns is nearest tick 3, not tick 2"
        );
    }

    /// **Section 7.3.6.1**, lower half, and the forward clamp that bounds it.
    ///
    /// The trial is at 3.4 ns, so its own tick is 3. The step reaches back to
    /// 0.9 ns, which puts the crossing at 2.4 ns, whose nearest tick is 2 — a
    /// slot the digital world has already left. Rounding alone would publish
    /// into the past; the clamp against the trial's own tick publishes it here
    /// instead. This is the direction in which nearest and floor must agree,
    /// and the assertion is that they do.
    ///
    /// The trial time is 3.4 ns rather than a round 3.0 ns because a decimal
    /// literal need not sit on the tick grid: the grid is defined by
    /// [`TimeResolution::ticks_to_seconds`], and `3.0e-9` parses a hair *below*
    /// `3.0 * 1e-9`, so it floors to tick 2 and would have made this a test of
    /// the wrong pair of ticks.
    #[test]
    fn a_crossing_before_the_middle_of_its_tick_is_clamped_forward_to_the_trial() {
        assert_eq!(
            published_tick_of_one_crossing(0.9e-9, 0.0, 3.4e-9, 2.5e-9),
            3,
            "a crossing rounding back to tick 2 must be clamped forward to the trial's tick 3"
        );
    }

    /// **Section 7.3.6.1**, the tie. A crossing landing exactly on a half tick
    /// is equidistant from two ticks, and `f64::round` is half-away-from-zero,
    /// so it goes to the later one.
    ///
    /// The step runs from 2.1 ns at 0.2 V to 2.9 ns at 1.0 V, so the 0.6 V
    /// threshold is crossed exactly half way, at 2.5 ns. The direction of the
    /// tie is pinned rather than left to be discovered, because it decides
    /// which slot a dead-centre transition is published into.
    #[test]
    fn a_crossing_exactly_on_the_half_tick_publishes_into_the_later_one() {
        assert_eq!(
            published_tick_of_one_crossing(2.1e-9, 0.2, 2.9e-9, 0.8e-9),
            3,
            "a crossing at exactly 2.5 ns ties, and the tie goes to tick 3"
        );
    }

    #[test]
    fn an_undefined_digital_level_stamps_the_midpoint_rather_than_refusing() {
        // `dac` is a `reg` no process has assigned yet: the one process that
        // would assign it waits on `trig`, which nothing drives, so it has not
        // run at the instant the bridge is first read. That is the ordinary
        // shape of a design that does not initialise its boundary output.
        //
        // The sensitivity is a discrete net rather than the module's own
        // `electrical p`, because `@(p)` on an analog net is not a digital
        // event control at all — Verilog-AMS LRM 2.4 reaches an analog
        // quantity from the discrete domain through an A/D connect, and
        // reaches an analog *event* through `cross`/`above` inside an analog
        // block. The front end refuses it, and what this test is about is the
        // undefined level, not the sensitivity that leaves it undefined.
        let source = r#"
module undriven(p, n, trig, dac);
  inout p, n; electrical p, n;
  input trig; wire trig;
  output dac; reg dac;
  always @(trig) dac <= 1'b0;
  analog I(p, n) <+ V(p, n);
endmodule
"#;
        let mut host = MixedSignalHost::compile(
            source,
            None,
            "xundriven",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .expect("compiles");
        host.add_dac_bridge("dac", 0, (2, 0), 1.0, 5.0, 100.0)
            .unwrap();
        assert_eq!(host.read_digital("dac").unwrap(), "x");

        begin(&mut host, 0);
        let mut rhs = Vec::new();
        host.stamp(
            &[0.0, 0.0],
            |_, _, _| {},
            |row, value| rhs.push((row, value)),
        )
        .expect("an x on a D/A bridge stamps rather than refusing");
        let row_one: f64 = rhs
            .iter()
            .filter(|&&(row, _)| row == 1)
            .map(|&(_, value)| value)
            .sum();
        // out_undef is the midpoint of 1 V and 5 V, over 100 ohms.
        assert!(
            (row_one - 0.03).abs() < 1e-15,
            "expected the 3 V midpoint through 100 ohms, got {row_one}"
        );
    }

    #[test]
    fn rejected_trial_rolls_back_process_resume_event_driver_and_bridge_state() {
        let mut host = host();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);

        begin(&mut host, 1);
        host.force_digital(&[("clk", "1")]).unwrap();
        assert_eq!(host.read_digital("q").unwrap(), "1");
        assert!((host.next_event_time().unwrap().unwrap() - 3.0e-9).abs() < 1.0e-20);
        host.reject_trial().unwrap();
        assert_eq!(host.read_digital("q").unwrap(), "0");
        assert_eq!(host.read_digital("clk").unwrap(), "z");
        assert_eq!(host.next_event_time().unwrap(), None);
    }

    #[test]
    fn checkpoint_resume_preserves_deltas_delays_and_resolved_drivers() {
        let mut direct = host();
        begin(&mut direct, 0);
        settle_and_accept(&mut direct, &[0.0; 4]);
        begin(&mut direct, 1);
        direct.force_digital(&[("clk", "1")]).unwrap();
        settle_and_accept(&mut direct, &[0.0; 4]);
        let checkpoint = direct.checkpoint().unwrap();

        let mut resumed = host();
        resumed.restore(&checkpoint).unwrap();
        for candidate in [&mut direct, &mut resumed] {
            begin(candidate, 3);
            settle_and_accept(candidate, &[0.0; 4]);
        }
        assert_eq!(
            direct.read_digital("q").unwrap(),
            resumed.read_digital("q").unwrap()
        );
        assert_eq!(
            direct.read_digital("dac").unwrap(),
            resumed.read_digital("dac").unwrap()
        );
        assert_eq!(
            direct.next_event_time().unwrap(),
            resumed.next_event_time().unwrap()
        );
    }

    #[test]
    fn co_timed_external_inputs_are_published_before_one_delta_settle() {
        let source = r#"
module simultaneous(p, n, a, b, q);
  inout p, n; electrical p, n;
  input a, b; output q; wire a, b; reg q;
  initial q = 1'b0;
  always @(posedge a or posedge b) q <= ~q;
  analog I(p, n) <+ V(p, n);
endmodule
"#;
        let mut host = MixedSignalHost::compile(
            source,
            None,
            "xsimultaneous",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .unwrap();
        begin(&mut host, 0);
        host.force_digital(&[("a", "1"), ("b", "1")]).unwrap();
        assert_eq!(
            host.read_digital("q").unwrap(),
            "1",
            "one sensitivity activation, not two sequential settles"
        );
    }

    #[test]
    fn mixed_runtime_fails_closed_on_malformed_and_non_mixed_sources() {
        let malformed = "module bad(p,n); inout p,n; electrical p,n; always @( endmodule";
        assert!(matches!(
            MixedSignalHost::compile(malformed, None, "xbad", &[1, 0], SchedulerLimits::default()),
            Err(MixedSignalError::Compile { .. })
        ));
        let pure_analog =
            "module a(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule";
        assert!(matches!(
            MixedSignalHost::compile(pure_analog, None, "xa", &[1, 0], SchedulerLimits::default()),
            Err(MixedSignalError::Compile { .. })
        ));
    }

    #[test]
    fn scheduler_resource_limit_aborts_a_mixed_combinational_loop() {
        let source = r#"
module mixed_osc(p, n, seed, q);
  inout p, n; electrical p, n;
  input seed; output q; wire seed; reg q;
  always @(q or seed) begin
    case (q) 1'b1: q <= 1'b0; default: q <= 1'b1; endcase
  end
  analog I(p, n) <+ V(p, n);
endmodule
"#;
        let limits = SchedulerLimits {
            max_delta_cycles_per_tick: 32,
            max_events_per_tick: 128,
            ..SchedulerLimits::default()
        };
        let mut host = MixedSignalHost::compile(source, None, "xosc", &[1, 0], limits).unwrap();
        host.add_adc_bridge("seed", 0, (3, 0), 0.4, 0.6).unwrap();
        begin(&mut host, 0);
        let error = host
            .settle_analog_bridges(&[0.0, 0.0, 1.0])
            .expect_err("loop must hit a scheduler ceiling");
        assert!(matches!(
            error,
            MixedSignalError::Digital(DigitalRunError::Scheduler(_))
        ));
        host.reject_trial().unwrap();
    }

    /// A trial that touches nothing must copy nothing.
    ///
    /// The cost ratchet for the copy-on-write rework, in
    /// `engine::xspice_settle_ratchet`'s style but scripted here rather than
    /// run off a deck, because the mixed host has no deck route yet. The
    /// structure it protects is the same one `SharedXspiceInstance` protects:
    /// a rollback capture is a reference-count bump, and the deep copy of the
    /// digital host is deferred to the first write through a handle the image
    /// still shares.
    #[test]
    fn mixed_trial_copy_ratchet() {
        // A ceiling, not a target. It used to be 41 over these 40 timepoints —
        // one copy of the analog cell per trial, because `begin_trial` always
        // writes the device's time and that write was the first after a
        // capture that shared it, plus one copy of the digital host for the
        // single trial that had an event due. The analog device is no longer
        // captured by a trial at all, so only the digital copies remain and
        // the whole run costs one.
        //
        // Everything after the first write in a trial (every A/D publication,
        // every Newton stamp) goes through a cell no image shares and costs
        // nothing, and the bridge tables are never written during a trial at
        // all.
        //
        // The digital figure is the one to watch: it is small because
        // `begin_trial` asks whether anything is due before taking the
        // mutable view. Drop that predicate and it becomes one per timepoint;
        // put the analog device back in the image and it becomes one more per
        // timepoint on top.
        const TIMEPOINTS: u64 = 40;
        const MAX_COPIES: u64 = 8;

        let mut host = host();
        settle_cost::reset();
        host.begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
            .unwrap();
        settle_and_accept(&mut host, &[0.0; 4]);
        for step in 1..TIMEPOINTS {
            // Deliberately off-grid and sub-tick, which is the shape a step
            // controller produces and the shape that used to be refused.
            let time = step as f64 * 1.3e-10;
            host.begin_trial(
                time,
                1.3e-10,
                IntegrationCoefficients::inactive(),
                false,
                false,
            )
            .unwrap();
            settle_and_accept(&mut host, &[0.0; 4]);
        }
        let copies = settle_cost::counts().mixed_trial_deep_copies;

        assert!(
            copies <= MAX_COPIES,
            "{copies} copy-on-write copies over {TIMEPOINTS} timepoints, over the ceiling of \
             {MAX_COPIES}. This is a cost regression, not a correctness failure: a rollback \
             capture must be a reference-count bump, and each cell must be copied only by the \
             first write that a capture still shares."
        );
        assert!(
            copies > 0,
            "a run that copies nothing at all means the counter and the work are no longer in \
             the same place, not that the work became free"
        );
    }

    /// IEEE 1364-2005 section 7.14.2 under a rejected trial: a trial that
    /// reaches a `trireg`'s charge decay decays it, and rejecting the trial
    /// restores the held value and the pending decay, which the analog
    /// stepper still sees as its next breakpoint.
    #[test]
    fn a_rejected_trial_restores_a_pending_charge_decay() {
        let source = "`timescale 1ns/1ns
            module cap(p); inout p; electrical p;
            reg d, en; trireg (large) #(0, 0, 5) t;
            bufif1 (t, d, en);
            initial begin d = 1; en = 1; #1 en = 0; #6 en = 1; end
            analog I(p) <+ 0.0;
            endmodule";
        let mut host =
            MixedSignalHost::compile(source, None, "cap", &[1], SchedulerLimits::default())
                .unwrap();
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0, 0.0]);
        begin(&mut host, 1);
        settle_and_accept(&mut host, &[0.0, 0.0]);
        let next = |host: &MixedSignalHost| host.next_event_time().unwrap().unwrap();
        assert!((next(&host) - 6e-9).abs() < 1e-20);
        assert_eq!(host.read_digital("t").unwrap(), "1");
        begin(&mut host, 6);
        assert_eq!(host.read_digital("t").unwrap(), "x");
        host.reject_trial().unwrap();
        assert_eq!(host.read_digital("t").unwrap(), "1");
        assert!((next(&host) - 6e-9).abs() < 1e-20);
        begin(&mut host, 6);
        settle_and_accept(&mut host, &[0.0, 0.0]);
        assert_eq!(host.read_digital("t").unwrap(), "x");
        assert!((next(&host) - 7e-9).abs() < 1e-20);
    }

    /// A rejected trial leaves the analog device's accepted record untouched.
    ///
    /// This is the property that lets the device sit outside the rollback
    /// image, so it is pinned rather than argued. The trial is driven the whole
    /// way — the timepoint, the timestep, the companion coefficients, a Newton
    /// stamp against a solution that is not the accepted one, and a boundary
    /// settle that publishes an A/D transition — and then rejected. Nothing in
    /// `VerilogADeviceCheckpoint` may move: it carries every accepted variable,
    /// every integration slot, every filter and detector record, and the
    /// `$discontinuity` edge.
    ///
    /// It also pins the digital half, which *is* in the image, so a change that
    /// took the analog device out of the image by taking the digital host out
    /// with it fails here rather than in a benchmark's waveform.
    #[test]
    fn a_rejected_trial_leaves_the_analog_device_accepted_state_untouched() {
        let mut host = host();
        // One accepted timepoint first, so the accepted record under test is a
        // record the device actually wrote rather than its construction state.
        begin(&mut host, 0);
        settle_and_accept(&mut host, &[0.0; 4]);

        let before_analog = host.analog.checkpoint_state().expect("accepted state");
        let before_digital = host.read_digital("q").expect("q reads");
        let before_time = host.state.accepted_time;
        let before_tick = host.state.accepted_tick;
        let before_voltages = host.state.accepted_adc_voltages.clone();
        let before_probes = host.state.accepted_probe_values.clone();
        let before_transitions = host.state.accepted_adc_transition_times.clone();
        let before_adc_history = host.state.adc_history.clone();
        let before_dac_history = host.state.dac_history.clone();

        // A trial that moves as much as a trial can. Node 3 — the third matrix
        // row, so the third entry — is over the A/D bridge's high threshold,
        // so the settle publishes a transition and runs the digital slot the
        // rising edge wakes.
        const DURING: [f64; 4] = [0.5, 0.0, 1.0, 0.0];
        begin(&mut host, 4);
        assert!(host.settle_analog_bridges(&DURING).is_ok());
        host.stamp(&DURING, |_, _, _| {}, |_, _| {})
            .expect("stamp during the trial");
        assert_ne!(
            host.read_digital("q").expect("q reads"),
            before_digital,
            "the trial has to move the digital half, or this pins nothing"
        );
        host.reject_trial().expect("reject");

        assert_eq!(
            host.analog.checkpoint_state().expect("accepted state"),
            before_analog,
            "a rejected trial moved the analog device's accepted record. That record is what \
             `MixedSignalHost::analog` promises a trial cannot reach without `accept_trial`, and \
             the device sits outside the rollback image on the strength of it"
        );
        assert_eq!(host.read_digital("q").expect("q reads"), before_digital);
        assert_eq!(host.state.accepted_time, before_time);
        assert_eq!(host.state.accepted_tick, before_tick);
        assert_eq!(host.state.accepted_adc_voltages, before_voltages);
        assert_eq!(host.state.accepted_probe_values, before_probes);
        assert_eq!(host.state.accepted_adc_transition_times, before_transitions);
        assert_eq!(host.state.adc_history, before_adc_history);
        assert_eq!(host.state.dac_history, before_dac_history);
    }
}
