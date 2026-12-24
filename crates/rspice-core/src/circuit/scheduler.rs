//! One owner for the circuit's discrete-event lanes.
//!
//! Two kernels queue activations the analog stepper has to land points for:
//! the HDL process wheel every enrolled mixed instance schedules into, and the
//! XSPICE code models' event queue. Both are driven by the same clock — the
//! analog solver's — and both answer the same two questions to it: *what is
//! next*, and *what is the smallest interval you can advance by*. Until this
//! type they answered them from different places, and each caller reached
//! through [`CircuitData`](super::CircuitData) into whichever sub-object it
//! happened to know about, folding the lanes again on its own rule.
//!
//! So the state that answers those questions lives here, and the questions are
//! methods on it. This is the façade step of the scheduler migration: the
//! fields are the same fields, moved rather than copied, and nothing about the
//! trial protocol, the bridges or the per-host wheel moves with them.

#[cfg(feature = "veriloga")]
#[path = "scheduler/trial.rs"]
mod trial;
#[cfg(all(test, feature = "veriloga"))]
pub(in crate::circuit) use trial::Trial;
#[cfg(feature = "veriloga")]
pub(in crate::circuit) use trial::{Candidate, MAX_BOUNDARY_SETTLE_PASSES, TrialKind, named};

use crate::Value;
use crate::xspice::event_scheduler::Instant;

use super::external_models::ScheduleOwner;

/// The instant a queued time is, or `None` when it is no instant at all.
///
/// Negative, infinite and NaN times name no point the analog stepper can land
/// on, so they are not activations. Every lane's time reaches here from a key
/// that was already an [`Instant`] — the XSPICE queue's bit pattern, an HDL
/// tick through `ticks_to_seconds` — so the conversion is exact and its
/// refusal is unreachable; it is written out rather than asserted because a
/// silently-taken NaN would otherwise win every fold.
fn activation_at(seconds: Value) -> Option<Instant> {
    Instant::from_seconds(seconds)
}

/// What the point a step lands on holds of the Verilog-A analog events due
/// there, the more cautious last, so the larger of two is what a point both
/// are due at holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AnalogEventLanding {
    /// The left limit: every change the events make acts from the step that
    /// leaves the point.
    LeftLimit,
    /// Possibly their change
    /// (`VerilogADevice::landing_can_hold_event_change`).
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    MayHoldChange,
}

impl AnalogEventLanding {
    /// [`Self::MayHoldChange`] where `held`, otherwise [`Self::LeftLimit`].
    #[cfg(feature = "veriloga")]
    pub(crate) fn holding_if(held: bool) -> Self {
        if held {
            Self::MayHoldChange
        } else {
            Self::LeftLimit
        }
    }
}

/// What an accepted point's models did to the equations the analog solver
/// integrates, loosest first, so the larger of two is what a point that saw
/// both did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ModelDiscontinuity {
    /// Nothing stepped: integration continues through the point.
    #[default]
    None,
    /// Only sampled-and-held inputs took new samples there, a discrete value
    /// copied off the analog solution at the point
    /// (`MixedSignalHost::candidate_steps_only_sampled_holds`). Integration
    /// restarts from the point at order one, and the step leaving it is the
    /// one the truncation error asks for.
    #[cfg(feature = "veriloga")]
    SampledHold,
    /// A model stepped the equations — a `$discontinuity`, a D/A drive, a
    /// discrete value an edge or a timer moved — and integration restarts
    /// from the point as from a breakpoint.
    Step,
}

impl ModelDiscontinuity {
    /// [`Self::Step`] where `stepped`, otherwise [`Self::None`].
    pub(crate) fn step_if(stepped: bool) -> Self {
        if stepped { Self::Step } else { Self::None }
    }

    /// Whether integration restarts from the point.
    pub(crate) fn restarts_integration(self) -> bool {
        self != Self::None
    }
}

/// One queued activation, with the owner a diagnostic names.
///
/// Borrowed, not rendered, for the reason [`ScheduleOwner`] gives: this is
/// produced once per accepted transient point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Activation<'a> {
    /// The exact instant the activation is due at.
    pub(crate) at: Instant,
    /// Whose schedule it is, when the lane can say whose.
    ///
    /// The HDL wheel also holds wakeups belonging to no module of the design —
    /// the host's own nonblocking-update wakeup, external bit drivers — and
    /// `None` is the honest answer for one of those.
    pub(crate) owner: Option<ScheduleOwner<'a>>,
}

impl Activation<'_> {
    /// The absolute time the stepper lands on.
    pub(crate) fn seconds(self) -> Value {
        self.at.seconds()
    }
}

/// Which activations a folded question is about.
///
/// The two callers that fold both lanes do not ask quite the same thing, and
/// the differences are physics rather than taste:
///
/// - The landing target ([`Self::landing`]) is the set of activations the
///   stepper *must* put an accepted point on. An HDL activation closer to the
///   accepted point than the solver's floor is left to the module that is
///   already coalescing it, because there is no analog instant between the two
///   to land on, and a target for it would only spend accepted points marching
///   at the floor. The code-model queue is not filtered that way: a coupled
///   event is landed whatever the floor is, and where it lands is
///   `landed_veriloga_event_time`'s question rather than this one's.
/// - The landing target at a run's origin ([`Self::origin_landing`]) takes the
///   HDL activations inside the floor as well. After a landing, the runtime
///   breakpoint list carries an activation that close, and the step is cut
///   onto it. At the origin no breakpoint has been solved, and the list hides
///   everything within its merge tolerance (ten floors) of time zero. The
///   first step then ran its full length over the activation and every one
///   after it. A module sampling the solution every 20 fs from 6 fs, in a run
///   whose floor is 10 fs, took all four samples inside a 20 ps first step.
///   Each read the solution at 20 ps. Landed here, the activation is put on
///   the floor (`landed_veriloga_event_time`), as one inside the floor after
///   any other point is.
/// - The sub-minimum schedule bound ([`Self::scheduled`]) asks whose schedule
///   is pacing the accepted points, so *both* lanes are filtered by one rule
///   instead: an activation is only one at all if it is strictly after the
///   accepted point. A lane holding nothing but a stale event must drop out
///   here rather than hide the other lane's live one, which is what filtering
///   after the fold instead of inside it would do.
///
/// Both take the code-model queue only when it is coupled to a mixed module.
/// Coupling is what makes those events landed rather than merely coalescible,
/// so an uncoupled queue paces no accepted point — it reaches the stepper
/// through the breakpoint list, which asks for its lane by itself
/// ([`CircuitScheduler::next_xspice_activation`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum ActivationLanes {
    /// Every activation either lane has queued strictly after the accepted
    /// point.
    Scheduled { accepted_time: Value },
    /// Every coupled code-model event, and every HDL activation the stepper
    /// has a legal interval to: `due - accepted_time >= hard_min_dt`, the same
    /// test the coordinator's own missed-breakpoint guard applies.
    Landing {
        accepted_time: Value,
        hard_min_dt: Value,
    },
    /// Every coupled code-model event, and every HDL activation strictly after
    /// the run's origin, the ones inside the floor included.
    OriginLanding { accepted_time: Value },
}

impl ActivationLanes {
    /// Everything the sub-minimum schedule bound calls a scheduled activation.
    pub(crate) const fn scheduled(accepted_time: Value) -> Self {
        Self::Scheduled { accepted_time }
    }

    /// The lanes `accepted_veriloga_event_time` must land a point on.
    pub(crate) const fn landing(accepted_time: Value, hard_min_dt: Value) -> Self {
        Self::Landing {
            accepted_time,
            hard_min_dt,
        }
    }

    /// The lanes the fold at a run's origin must land a point on.
    pub(crate) const fn origin_landing(accepted_time: Value) -> Self {
        Self::OriginLanding { accepted_time }
    }

    /// Whether an HDL activation at `seconds` is one this question counts.
    fn admits_hdl(self, seconds: Value) -> bool {
        match self {
            Self::Scheduled { accepted_time } | Self::OriginLanding { accepted_time } => {
                seconds > accepted_time
            }
            Self::Landing {
                accepted_time,
                hard_min_dt,
            } => seconds - accepted_time >= hard_min_dt,
        }
    }

    /// Whether a coupled code-model activation at `seconds` is one this
    /// question counts.
    fn admits_xspice(self, seconds: Value) -> bool {
        match self {
            Self::Scheduled { accepted_time } => seconds > accepted_time,
            Self::Landing { .. } | Self::OriginLanding { .. } => true,
        }
    }
}

/// Every discrete-event lane the analog stepper shares its clock with.
///
/// Owned by [`CircuitData`](super::CircuitData), one per circuit. A circuit
/// with no code model and no mixed module has one of these too; every lane in
/// it is then empty and every question answers `None`.
#[derive(Debug, Clone)]
pub(crate) struct CircuitScheduler {
    /// Resolved event-node values, per-driver state, and event times, shared
    /// with rollback snapshots until an event writes through them.
    pub(crate) xspice_event_values: crate::xspice::SharedXspiceEventValues,
    /// Circuit-level XSPICE digital event queue, shared with rollback
    /// snapshots until an event is scheduled or drained.
    pub(crate) xspice_event_queue: crate::xspice::SharedXspiceEventQueue,
    /// Net-to-instance sensitivity for the settle loop, built on first use.
    /// Derived from port directions and connections, so it is not part of any
    /// rollback snapshot.
    pub(crate) xspice_event_dispatch: Option<super::xspice_dispatch::XspiceEventDispatch>,
    /// `.options maxevtiter`: the passes one event settle may take, in place
    /// of the dispatch's own bound (see
    /// [`super::xspice_dispatch::XspiceEventDispatch::max_event_passes`]).
    pub(crate) xspice_max_event_passes: Option<u32>,
    /// One process, driver and event-queue authority for every mixed HDL
    /// instance.
    #[cfg(feature = "veriloga")]
    pub(crate) mixed_digital_coordinator: Option<crate::xspice::verilog::MixedDigitalCoordinator>,
    /// Original XSPICE drivers attached to the coordinator's event-bit groups.
    ///
    /// Present exactly when a code model shares an event net with a mixed
    /// module, which is what makes the whole XSPICE queue a lane the stepper
    /// lands points for rather than one the breakpoint manager may coalesce.
    #[cfg(feature = "veriloga")]
    pub(super) mixed_xspice_bindings:
        Option<std::sync::Arc<super::external_models::XspiceDigitalBindings>>,
    /// What the event nets did since the last accepted point, as the point
    /// being published drained it from both halves' journals.
    pub(super) event_changes: crate::xspice::event_trace::EventChanges,
    /// Nets the next accepted point publishes whether or not they change.
    pub(super) held_event_nets: Vec<super::NodeId>,
    /// Where each net the HDL half publishes reads its value.
    #[cfg(feature = "veriloga")]
    pub(super) published_hdl_nets: super::mixed_signal::PublishedHdlNets,
    /// Smallest interval the analog solver may advance by, or zero when
    /// nothing has declared one. See [`Self::set_analog_step_floor`].
    analog_step_floor: Value,
    /// One candidate ledger per enrolled mixed instance, in circuit
    /// registration order.
    ///
    /// The facts about one candidate timepoint that the solver's rolled-back
    /// Newton probes must not erase: which bridges a write inside the interval
    /// carried, and the switching a rejected probe observed. They belong to the
    /// candidate rather than to any trial opened on it, so they are parked here
    /// between trials and lent to the instances for the life of one — see
    /// [`Trial`]'s open and drop. Between trials this holds the live facts;
    /// during one it holds the place-holders the instances swapped out.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) ledgers: Vec<crate::xspice::verilog::CandidateLedger>,
    /// Whether the next probe trial evaluates the solved candidate; see
    /// `CircuitData::mark_mixed_trial_solved`.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) mixed_trial_is_solved: bool,
    /// The minimum timestep of the candidate inspection the next probe trial
    /// is to record its findings for; see
    /// [`super::MixedInspectionRecord`].
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) inspection_request: Option<crate::Value>,
    /// What that probe trial found, until the engine takes it.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) inspection_record: Option<super::MixedInspectionRecord>,
    /// Whether a time-zero trial has been kept as the held equilibrium.
    ///
    /// Such a circuit belongs to an operating point, a DC sweep or a
    /// small-signal bias, and never to a transient: its discrete half has
    /// already run its `initial` blocks, so a transient started on it would
    /// begin from a settled state rather than from time zero.
    #[cfg(feature = "veriloga")]
    equilibrium_committed: bool,
}

impl CircuitScheduler {
    /// An empty scheduler: no code-model queue, no HDL wheel, no floor.
    pub(crate) fn new() -> Self {
        Self {
            xspice_event_values: crate::xspice::SharedXspiceEventValues::default(),
            xspice_event_queue: crate::xspice::SharedXspiceEventQueue::new(),
            xspice_event_dispatch: None,
            xspice_max_event_passes: None,
            #[cfg(feature = "veriloga")]
            mixed_digital_coordinator: None,
            #[cfg(feature = "veriloga")]
            mixed_xspice_bindings: None,
            event_changes: Default::default(),
            held_event_nets: Vec::new(),
            #[cfg(feature = "veriloga")]
            published_hdl_nets: Default::default(),
            analog_step_floor: 0.0,
            #[cfg(feature = "veriloga")]
            ledgers: Vec::new(),
            #[cfg(feature = "veriloga")]
            equilibrium_committed: false,
            #[cfg(feature = "veriloga")]
            mixed_trial_is_solved: false,
            #[cfg(feature = "veriloga")]
            inspection_request: None,
            #[cfg(feature = "veriloga")]
            inspection_record: None,
        }
    }

    /// Record that a held equilibrium was committed on this circuit.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) fn note_equilibrium_commit(&mut self) {
        self.equilibrium_committed = true;
    }

    /// Whether a held equilibrium was committed on this circuit.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) fn has_equilibrium_commit(&self) -> bool {
        self.equilibrium_committed
    }

    /// Forget a held equilibrium when a fresh analysis resets every
    /// participant to its initial state.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) fn clear_equilibrium_commit(&mut self) {
        self.equilibrium_committed = false;
    }

    /// Whether a code model shares an event net with a mixed module.
    ///
    /// What makes the code-model queue a lane the stepper lands points for
    /// rather than one the breakpoint manager may coalesce, and therefore what
    /// [`Self::next_activation`] tests before folding it.
    pub(crate) fn has_coupled_event_nets(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.mixed_xspice_bindings.is_some()
        }
        #[cfg(not(feature = "veriloga"))]
        {
            false
        }
    }

    /// The earliest activation across both lanes, and its owner.
    ///
    /// One fold, one rule. Each lane is admitted or dropped on its own — which
    /// is what keeps a lane holding a stale event from hiding the other lane's
    /// live one — and the earliest of what is left wins. Ties go to the HDL
    /// wheel, which is the landed same-instant order across the two kernels:
    /// HDL events run, then the code models' wave.
    pub(crate) fn next_activation(
        &self,
        lanes: ActivationLanes,
    ) -> Result<Option<Activation<'_>>, crate::SimulationError> {
        let mut earliest = self
            .next_hdl_activation()?
            .filter(|activation| lanes.admits_hdl(activation.seconds()));
        if self.has_coupled_event_nets()
            && let Some(coupled) = self.next_xspice_activation()
            && lanes.admits_xspice(coupled.seconds())
            && earliest.is_none_or(|held| coupled.at < held.at)
        {
            earliest = Some(coupled);
        }
        Ok(earliest)
    }

    /// The HDL wheel's earliest activation across every enrolled instance,
    /// with the instance that owns the process it belongs to.
    ///
    /// One of the two entries in the runtime breakpoint list, which carries
    /// each lane's own next activation rather than the earliest of them.
    pub(crate) fn next_hdl_activation(
        &self,
    ) -> Result<Option<Activation<'_>>, crate::SimulationError> {
        let Some((instance, seconds)) = self.next_hdl_event()? else {
            return Ok(None);
        };
        Ok(activation_at(seconds).map(|at| Activation {
            at,
            owner: instance.map(ScheduleOwner::veriloga),
        }))
    }

    /// The code-model queue's earliest activation, coupled or not.
    ///
    /// Infallible: the queue's key already *is* an instant, so there is no
    /// tick arithmetic here to refuse. Every driver in it is a code model's
    /// output port, so the answer is never anonymous.
    pub(crate) fn next_xspice_activation(&self) -> Option<Activation<'_>> {
        let (instance, seconds) = self.xspice_event_queue.next_event_instance()?;
        Some(Activation {
            at: activation_at(seconds)?,
            owner: Some(ScheduleOwner::code_model(instance)),
        })
    }

    /// The wheel's earliest activation as the coordinator reports it.
    ///
    /// A build without the Verilog-A/AMS route has no wheel, so this is where
    /// the feature gate stops and every question above it is one body under
    /// every feature set.
    #[cfg(feature = "veriloga")]
    fn next_hdl_event(&self) -> Result<Option<(Option<&str>, Value)>, crate::SimulationError> {
        self.mixed_digital_coordinator
            .as_ref()
            .map(|coordinator| coordinator.next_event_time().map_err(shared_error))
            .transpose()
            .map(Option::flatten)
    }

    #[cfg(not(feature = "veriloga"))]
    fn next_hdl_event(&self) -> Result<Option<(Option<&str>, Value)>, crate::SimulationError> {
        Ok(None)
    }

    /// Declare the smallest interval the analog solver may advance by.
    ///
    /// A module's discrete half schedules on its own declared precision, which
    /// can be far finer than this. Telling every lane what the analog side can
    /// resolve is what makes an activation inside that window land instead of
    /// being reported as a breakpoint the stepper skipped: without it the two
    /// halves disagree about what "stepped past an activation" means, and a
    /// schedule the analog side merely cannot resolve is reported as a lost
    /// breakpoint.
    ///
    /// One floor, every lane. A code model sharing an event net with a mixed
    /// module schedules on the same picosecond-and-finer grid — ngspice clamps
    /// a gate delay at 1 ps, which is a tenth of the minimum a one-second
    /// maximum timestep leaves the solver — and its events are landed by the
    /// same contract as an HDL tick, so its guard needs the same interval to
    /// measure against rather than a second knob. The value is normalized once
    /// here and stored once here; the coordinator holds a published copy of
    /// this one value so that its own missed-breakpoint guard can read it
    /// without the circuit, and [`Self::analog_step_floor`] is what everything
    /// else reads: the event lattice below, and the window every code model
    /// counts as its current instant, coupled or not, which is why the floor
    /// is kept in a build without mixed modules too.
    pub(crate) fn set_analog_step_floor(&mut self, floor: Value) {
        self.analog_step_floor = if floor.is_finite() && floor > 0.0 {
            floor
        } else {
            0.0
        };
        #[cfg(feature = "veriloga")]
        {
            if let Some(coordinator) = self.mixed_digital_coordinator.as_mut() {
                coordinator.set_analog_step_floor(self.analog_step_floor);
            }
            self.publish_event_lattice();
        }
    }

    /// Hand the code-model queue the HDL tick lattice it keys outputs on, or
    /// take it away.
    ///
    /// Present exactly when the queue is coupled — a code model shares an
    /// event net with a mixed module — and then made of the coordinator's
    /// kernel resolution and this scheduler's one floor, so a coupled output
    /// within one coincidence window of a tick image is keyed at that image
    /// ([`crate::xspice::event_scheduler::Instant`]'s "one instant, one key").
    /// Called where either input moves: the coupling, and every floor this
    /// scheduler is told. The queue is only written when the lattice changes,
    /// so a floor raised once per binade is the only copy a shared snapshot
    /// of the queue pays for.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) fn publish_event_lattice(&mut self) {
        let lattice = self
            .mixed_xspice_bindings
            .as_ref()
            .and(self.mixed_digital_coordinator.as_ref())
            .map(crate::xspice::verilog::MixedDigitalCoordinator::event_lattice);
        if self.xspice_event_queue.lattice() != lattice {
            self.xspice_event_queue.make_mut().set_lattice(lattice);
        }
    }

    /// The floor every lane measures a stepped-past activation against, or
    /// zero when no solver has declared one.
    pub(crate) fn analog_step_floor(&self) -> Value {
        self.analog_step_floor
    }

    /// How an instant a code model or a mixed module asks the stepper to land
    /// on is keyed, for the requests made at `requested_at`.
    ///
    /// A request is a discrete instant like an output, and a coupled run keys
    /// it by the outputs' rule ([`Instant::canonical`], "one instant, one
    /// key"): within one coincidence window of an HDL tick image it is that
    /// image. A zero-duration D/A edge on a tick completes a picosecond later
    /// as a sum, which can fall an ulp either side of the next tick's image,
    /// and that image is where the outputs read off the completed edge are
    /// keyed. Requested at the sum, the stepper landed on it and then again one
    /// floor later for those outputs, and restarted from that floor-sized step;
    /// requested at the image, one point serves both.
    ///
    /// The instant itself in an uncoupled run, which has no lattice to be
    /// canonical on.
    pub(crate) fn request_key(
        &self,
        requested_at: Value,
    ) -> impl Fn(Value) -> Value + Copy + use<> {
        #[cfg(feature = "veriloga")]
        let keyed = self
            .xspice_event_queue
            .lattice()
            .zip(Instant::from_seconds(requested_at));
        #[cfg(not(feature = "veriloga"))]
        let _ = requested_at;
        move |seconds| {
            #[cfg(feature = "veriloga")]
            if let Some((lattice, from)) = keyed
                && let Some(at) = Instant::from_seconds(seconds)
            {
                return at.canonical(lattice, from).seconds();
            }
            seconds
        }
    }
}

impl super::CircuitData {
    /// [`CircuitScheduler::request_key`], for the stepper that holds the
    /// circuit rather than the scheduler.
    pub(crate) fn breakpoint_request_key(
        &self,
        requested_at: Value,
    ) -> impl Fn(Value) -> Value + Copy + use<> {
        self.scheduler.request_key(requested_at)
    }

    /// [`CircuitScheduler::next_activation`], for the stepper that holds the
    /// circuit rather than the scheduler.
    pub(crate) fn next_activation(
        &self,
        lanes: ActivationLanes,
    ) -> Result<Option<Activation<'_>>, crate::SimulationError> {
        self.scheduler.next_activation(lanes)
    }

    /// [`CircuitScheduler::next_hdl_activation`].
    pub(crate) fn next_hdl_activation(
        &self,
    ) -> Result<Option<Activation<'_>>, crate::SimulationError> {
        self.scheduler.next_hdl_activation()
    }

    /// Whether the wheel's next activation is a landing only
    /// ([`crate::numerics::integration::BreakpointManager::replace_landings`]):
    /// no instance the analog side can see is among those it may wake. See
    /// `MixedDigitalCoordinator::activation_restarts`.
    pub(crate) fn next_hdl_activation_is_landing(&self) -> bool {
        #[cfg(feature = "veriloga")]
        {
            self.scheduler
                .mixed_digital_coordinator
                .as_ref()
                .is_some_and(|coordinator| !coordinator.activation_restarts())
        }
        #[cfg(not(feature = "veriloga"))]
        {
            false
        }
    }

    /// [`CircuitScheduler::next_xspice_activation`].
    pub(crate) fn next_xspice_activation(&self) -> Option<Activation<'_>> {
        self.scheduler.next_xspice_activation()
    }

    /// Run the HDL wheel ahead of the accepted point to `horizon` seconds,
    /// the furthest the stepper can step from it, so that
    /// [`Self::next_hdl_activation`] answers with the first activation the
    /// analog side can see rather than the first one queued. See
    /// `MixedDigitalCoordinator::run_ahead`.
    pub(crate) fn run_hdl_ahead(&mut self, horizon: Value) -> Result<(), crate::SimulationError> {
        #[cfg(feature = "veriloga")]
        if let Some(coordinator) = self.scheduler.mixed_digital_coordinator.as_mut() {
            let instances = &self.xspice_instances;
            coordinator
                .run_ahead(&self.mixed_signal_hosts, horizon, &|| {
                    code_model_reach(instances)
                })
                .map_err(shared_error)?;
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = horizon;
        Ok(())
    }

    /// Publish the transient stepper's hard minimum timestep to every lane.
    ///
    /// The scheduler stores and normalizes it once; every mixed module holds a
    /// published copy of that one value, because a host's own
    /// missed-breakpoint guard runs deep inside a trial where the circuit is
    /// split apart and the scheduler is not reachable.
    pub(crate) fn set_analog_step_floor(&mut self, floor: Value) {
        self.scheduler.set_analog_step_floor(floor);
        #[cfg(feature = "veriloga")]
        {
            let floor = self.scheduler.analog_step_floor();
            for host in &mut self.mixed_signal_hosts {
                host.set_analog_step_floor(floor);
            }
        }
    }

    /// Hand every HDL wheel the solver's absolute voltage tolerance, which an
    /// `absdelta` that omits `expr_tol` locates its events to (see
    /// `MixedDigitalCoordinator::set_absdelta_expression_tolerance`).
    pub(crate) fn set_absdelta_expression_tolerance(&mut self, voltage_abstol: Value) {
        #[cfg(feature = "veriloga")]
        {
            if let Some(coordinator) = self.scheduler.mixed_digital_coordinator.as_mut() {
                coordinator.set_absdelta_expression_tolerance(voltage_abstol);
            }
            for host in &mut self.mixed_signal_hosts {
                host.set_absdelta_expression_tolerance(voltage_abstol);
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = voltage_abstol;
    }

    /// Tell the HDL wheel which tick a wake from the XSPICE kernel takes:
    /// the tick at or before its event under the ngspice dialect, as
    /// ngspice-46's `d_cosim` delivers it, and the nearest one otherwise
    /// (`Instant::foreign_event_tick`).
    pub(crate) fn set_foreign_event_tick(&mut self, ngspice: bool) {
        #[cfg(feature = "veriloga")]
        if let Some(coordinator) = self.scheduler.mixed_digital_coordinator.as_mut() {
            coordinator.set_foreign_event_tick(if ngspice {
                crate::xspice::event_scheduler::ForeignEventTick::Floor
            } else {
                crate::xspice::event_scheduler::ForeignEventTick::Nearest
            });
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = ngspice;
    }

    /// Lend the parked candidate ledgers to `hosts` for the length of `act`.
    ///
    /// An enrolled instance's ledger lives on the scheduler between trials —
    /// see [`CircuitScheduler::ledgers`] — so an instance method that reads or
    /// clears `self.scratch.ledger` outside a trial acts on the place-holder
    /// the last trial's bracket swapped back, not on the facts. Anything that
    /// has to reach the facts from outside a trial borrows them here, through
    /// the same swap [`Trial`] opens and drops with, so there is one bracket
    /// and not a second clearing site that has to be kept in step with it.
    ///
    /// `hosts` is passed rather than read off the circuit because the one
    /// caller works on a staged clone: a failed analysis start must leave the
    /// previous instances in place.
    #[cfg(feature = "veriloga")]
    pub(in crate::circuit) fn with_candidate_ledgers<R>(
        &mut self,
        hosts: &mut [crate::xspice::verilog::MixedSignalHost],
        act: impl FnOnce(&mut [crate::xspice::verilog::MixedSignalHost]) -> R,
    ) -> R {
        self.scheduler
            .ledgers
            .resize_with(hosts.len(), Default::default);
        swap_candidate_ledgers(hosts, &mut self.scheduler.ledgers);
        let installed = InstalledLedgers {
            parked: &mut self.scheduler.ledgers,
            hosts,
        };
        act(&mut *installed.hosts)
    }
}

/// The parked ledgers, lent to a set of instances for the length of a scope.
///
/// A guard rather than a pair of calls because the closure it brackets can
/// refuse part way through a list of instances, and the facts have to go back
/// to the scheduler on that path exactly as on the one that succeeds.
#[cfg(feature = "veriloga")]
struct InstalledLedgers<'a> {
    parked: &'a mut Vec<crate::xspice::verilog::CandidateLedger>,
    hosts: &'a mut [crate::xspice::verilog::MixedSignalHost],
}

#[cfg(feature = "veriloga")]
impl Drop for InstalledLedgers<'_> {
    fn drop(&mut self) {
        swap_candidate_ledgers(self.hosts, self.parked);
    }
}

/// Exchange each instance's candidate ledger with the one parked beside it.
///
/// The whole of the bracket: a swap, so exactly one copy of the facts is live
/// at any instant and calling this a second time puts everything back. Neither
/// side allocates — both keep the capacity the last candidate left them.
#[cfg(feature = "veriloga")]
pub(in crate::circuit) fn swap_candidate_ledgers(
    hosts: &mut [crate::xspice::verilog::MixedSignalHost],
    parked: &mut [crate::xspice::verilog::CandidateLedger],
) {
    for (host, ledger) in hosts.iter_mut().zip(parked.iter_mut()) {
        host.install_candidate_ledger(ledger);
    }
}

/// [`swap_candidate_ledgers`] for the instances at `indices` alone: the
/// ones a trial is open on.
#[cfg(feature = "veriloga")]
pub(in crate::circuit) fn swap_candidate_ledgers_of(
    hosts: &mut [crate::xspice::verilog::MixedSignalHost],
    parked: &mut [crate::xspice::verilog::CandidateLedger],
    indices: &[u32],
) {
    for &index in indices {
        let index = index as usize;
        if let (Some(host), Some(ledger)) = (hosts.get_mut(index), parked.get_mut(index)) {
            host.install_candidate_ledger(ledger);
        }
    }
}

/// The code models as the coordinator's rule on restarts sees them: the
/// event nets each reads and writes, and whether it has an analog port.
#[cfg(feature = "veriloga")]
fn code_model_reach(
    instances: &[crate::xspice::SharedXspiceInstance],
) -> Vec<crate::xspice::verilog::CodeModelReach> {
    use crate::xspice::PortDirection;
    instances
        .iter()
        .map(|instance| {
            let mut reads = Vec::new();
            instance.for_each_event_input_net(|_, node| reads.push(node));
            let mut writes = Vec::new();
            for (port, connection) in instance.ports().iter().zip(instance.connections()) {
                if !matches!(port.direction, PortDirection::Out | PortDirection::InOut) {
                    continue;
                }
                writes.extend(connection.event_nodes());
            }
            crate::xspice::verilog::CodeModelReach {
                reads,
                writes,
                analog: instance.drives_continuous_outputs() || instance.has_analog_stamp_surface(),
            }
        })
        .collect()
}

/// A digital-execution failure, as the circuit reports it.
#[cfg(feature = "veriloga")]
pub(super) fn shared_error(
    error: crate::xspice::verilog::MixedSignalError,
) -> crate::SimulationError {
    match error {
        crate::xspice::verilog::MixedSignalError::Aborted => crate::SimulationError::Aborted,
        crate::xspice::verilog::MixedSignalError::ResourceLimit(error) => error.into(),
        // A system call this build does not support yet stays a typed
        // capability refusal.
        crate::xspice::verilog::MixedSignalError::Digital(
            crate::xspice::verilog::DigitalRunError::Unsupported(refusal),
        ) => crate::SimulationError::UnsupportedCapability(refusal),
        error => {
            crate::SimulationError::Circuit(format!("mixed circuit digital execution: {error}"))
        }
    }
}
