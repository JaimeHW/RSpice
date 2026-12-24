//! Transient Time-Domain Analysis
//!
//! This module provides time-domain simulation using:
//! - Adaptive timestep control with LTE estimation
//! - TrapGear method switching for stability
//! - Optional waveform compression for long simulations
//! - Cooperative abort for responsive cancellation

mod compress;
mod fft;
mod hdl_variables;
mod integral_trace;
mod lead_power;
mod post_results;
mod shell_codec;
mod sink_route;
use super::result::canonical_event_name;
use super::{
    DigitalBusDeclaration, Engine, SimulationError, SpiceDialect, TransientPostResults,
    TransientResult,
};
use crate::abort_signal::{AbortSignal, DigitalEventCode, NoAbort, TransientDigitalBus};
use crate::analysis::transient::EventOnlyNetKind;
use crate::config::{NonlinearPolicy, TimestepPolicy};
pub use compress::{AcceptedTransientPoints, AcceptedTransientRows};
#[cfg(test)]
use compress::{
    TransientCompressionOutputSchedule, accepted_transient_channels, compress_transient_result,
    verify_compressed_transient_error,
};
pub(in crate::engine) use integral_trace::TransientIntegralTrace;
pub use shell_codec::{TRANSIENT_SHELL_ANNOTATION, decode_transient_shell, encode_transient_shell};
pub use sink_route::{SinkTransient, TransientLeadPower};
// Only the unit tests below construct these records directly; the
// production paths in this module receive them already built.
use crate::circuit::{AnalogEventLanding, SolutionDependentCompanionStep, SourceTimeSide};
#[cfg(test)]
use crate::device::DistributedRlgc;
use crate::device::semiconductor::{
    BJT_DYNAMIC_CHARGE_COUNT, BJT_EXTERNAL_STATE_DIM, BJT_INTERNAL_STATE_DIM, BjtChargeBranch,
    BjtChargeSnapshot,
};
use crate::engine::waveform::{
    CompressionConfig, TransientChannelAvailability, TransientChannelDescriptor,
    TransientChannelRole, TransientChannelSample, TransientCompressedChannel,
    TransientCompressionErrorObservation, TransientCompressionReport, TransientResultCompressed,
    TransientResultIdentity, TransientSampleAbsence,
};
use crate::netlist::{
    AnalysisCommand, InstanceBodies, OutputAnalysisKind, OutputDirectiveKind, OutputSymbolKind,
    SaveSet, SaveSignal, XyceOutputIntervalSchedule, is_device_lead_current_accessor,
    measure_output_dependencies,
};
use crate::numerics::integration::{
    BranchChargeHistory, BreakpointManager, BreakpointStepPolicy, CompanionCoefficients,
    IntegrationMethod, LteEstimator, TimestepController, TransientErrorControl,
    TransientLteReference, TrapGearController, XyceBreakpointSpanCeiling,
    nonlinear_charge_companion_terms, xyce_iteration_step_accepts, xyce_iteration_step_scale,
};
use crate::numerics::xyce_hard_min_timestep;
use crate::{Netlist, Value};
pub use post_results::{evaluate_transient_fourier_results, evaluate_transient_post_results};
use std::collections::{HashMap, HashSet};

use xyce_dae::{XyceDaeResidualError, XyceOneStepOrder, XyceOneStepWorkspace};

/// How a transient analysis establishes its initial state.
///
/// This is explicit execution state rather than a property of an entire
/// netlist: a deck may contain several `.TRAN` cards with different UIC
/// selections, and checkpoint continuation must preserve the selected card's
/// mode exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransientStartupMode {
    /// Solve the DC operating point before beginning integration.
    OperatingPoint,
    /// Skip the operating point and seed state from `.IC` and device `IC=`.
    Uic,
}

impl TransientStartupMode {
    #[inline]
    pub const fn from_uic(uic: bool) -> Self {
        if uic { Self::Uic } else { Self::OperatingPoint }
    }

    #[inline]
    pub const fn is_uic(self) -> bool {
        matches!(self, Self::Uic)
    }
}

/// Reproduce `StaticMatrix::raw_residual_norms` for an already formed direct
/// Xyce DAE residual.  The scaled sum-of-squares recurrence and its initial
/// value are part of the status-test arithmetic, so this is intentionally not
/// a generic `sqrt(sum(r*r))` helper.  A non-finite residual has infinite
/// norms there, which no status test accepts, so the trial fails as any
/// other unconverged iterate does rather than ending the run.
fn direct_xyce_dae_norms(residual: &[Value]) -> (Value, Value) {
    let mut inf_norm: Value = 0.0;
    let mut l2_scale: Value = 0.0;
    let mut l2_sum_squares: Value = 1.0;
    for &value in residual {
        if !value.is_finite() {
            return (Value::INFINITY, Value::INFINITY);
        }
        let magnitude = value.abs();
        inf_norm = inf_norm.max(magnitude);
        if magnitude != 0.0 {
            if l2_scale < magnitude {
                let ratio = l2_scale / magnitude;
                l2_sum_squares = 1.0 + l2_sum_squares * ratio * ratio;
                l2_scale = magnitude;
            } else {
                let ratio = magnitude / l2_scale;
                l2_sum_squares += ratio * ratio;
            }
        }
    }
    let l2_norm = if l2_scale == 0.0 {
        0.0
    } else {
        l2_scale * l2_sum_squares.sqrt()
    };
    (inf_norm, l2_norm)
}

/// A direct Xyce DAE correction a trial could not form.
///
/// The trial's own Q, F and B loads, or the correction they form, leaving
/// the finite range is the assembled system overflowing at a diverging
/// iterate: the matrix path reports exactly that as [`SolverError::Overflow`]
/// and the step rejects it (see `rejectable_trial_detail`), so this path does
/// too. A malformed vector, a non-finite accepted history or an invalid step
/// is structural and still ends the run.
///
/// [`SolverError::Overflow`]: crate::solver::SolverError::Overflow
fn direct_dae_correction_error(error: XyceDaeResidualError) -> SimulationError {
    if error.is_nonfinite_trial() {
        log::debug!("direct Xyce DAE trial left the finite range: {error}");
        SimulationError::Solver(crate::solver::SolverError::Overflow)
    } else {
        SimulationError::Circuit(error.to_string())
    }
}

/// Choose the update quantity used by Xyce's two transient nonlinear solvers.
/// DampedNewton consumes the linear solver's search direction directly. NOX
/// intentionally reconstructs `x - old_x` after its line-search update, so it
/// must retain the candidate-difference path even when the underlying linear
/// system happened to use correction form.
#[inline]
pub(in crate::engine) fn select_xyce_transient_update_norm(
    uses_damped_newton: bool,
    solved_correction_norm: Option<Value>,
    candidate_difference_norm: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    if uses_damped_newton {
        solved_correction_norm
    } else {
        candidate_difference_norm()
    }
}

#[inline]
const fn transient_newton_uses_correction_form(
    has_direct_correction_rhs: bool,
    uses_inductor_correction: bool,
    uses_xyce_damped_newton: bool,
) -> bool {
    has_direct_correction_rhs || uses_inductor_correction || uses_xyce_damped_newton
}

#[inline]
const fn allows_postsolve_gmin_rescue(xyce_iteration_error_control: bool) -> bool {
    // Xyce returns a failed transient DampedNewton/NOX solve directly to
    // StepErrorControl. Its ERROPTION=1 path therefore retries at /8 without
    // RSpice's post-solver system deformation.
    !xyce_iteration_error_control
}

/// Rejected attempts of the current point that bear on Newton's trust region.
///
/// A Verilog-A event refinement rejects a candidate whose Newton solve
/// converged, only because its endpoint lies past a `cross`/`above` root; the
/// retry lands on the root with the event body applied. Counting it as a
/// recovery retry armed the global nodal clamp on the landing, and the clamp
/// walks a node 0.2 V per iteration at most: an event that steps an output by
/// 20 V, which one linear solve reaches, failed Newton on every landing that
/// took two refinements, until the step reached the floor and the run died.
#[inline]
const fn newton_recovery_retries(retry_count: usize, event_refinement_retries: usize) -> usize {
    retry_count.saturating_sub(event_refinement_retries)
}

#[inline]
const fn xyce_rejected_attempt_order(
    xyce_iteration_error_control: bool,
    attempted_order: u8,
    lte_recovery_order: u8,
) -> u8 {
    if xyce_iteration_error_control {
        attempted_order
    } else {
        lte_recovery_order
    }
}

#[inline]
const fn xyce_startup_or_restart_order(_configured_min_order: u8) -> u8 {
    // Xyce OneStep/Gear12 always initializes at order one. MINORD constrains
    // later error-control demotion; it does not alter initialization.
    1
}

#[inline]
const fn xyce_lte_recovery_order(candidate_order: u8, configured_min_order: u8) -> u8 {
    if candidate_order < configured_min_order {
        configured_min_order
    } else {
        candidate_order
    }
}

/// Propose `resume`, the step a landing only cut, where it is longer than
/// the controller's own proposal.
fn resume_after_landing(timestep: &mut TimestepController, resume: Option<Value>) {
    if let Some(resume) = resume
        && resume > timestep.dt()
    {
        timestep.force_step(resume);
    }
}

/// Leave a formula's sample with `step`, unless the controller's proposal, or
/// the `approach` a root chase interrupted, is shorter.
fn leave_sample(timestep: &mut TimestepController, step: Option<Value>, approach: Option<Value>) {
    let proposal = approach.map_or(timestep.dt(), |approach| approach.max(timestep.dt()));
    if let Some(step) = step.map(|step| step.min(proposal))
        && step != timestep.dt()
    {
        timestep.force_step(step);
    }
}

/// 1 where the step accepted at `t` ends where the longest step cut a
/// locked step short, a fixed interval after its start; 0 elsewhere.
fn cut_short(cut_end: Option<Value>, t: Value) -> Value {
    let roundoff = 64.0 * Value::EPSILON * t.abs();
    if cut_end.is_some_and(|end| (end - t).abs() <= roundoff) {
        1.0
    } else {
        0.0
    }
}

#[inline]
fn xyce_iteration_retry_timestep(rejected_dt: Value, hard_min_dt: Value, max_dt: Value) -> Value {
    (rejected_dt * 0.125).clamp(hard_min_dt, max_dt)
}

/// The exact target the stepper lands on next, what its point holds of the
/// Verilog-A analog events that own it (`None` where only discrete activations
/// do), and whether a discrete activation is among the instants it serves.
///
/// `origin` is the fresh run's fold at time zero, where an HDL activation
/// inside the floor is landed too (`circuit::ActivationLanes::origin_landing`).
fn accepted_veriloga_event_time(
    circuit: &mut crate::circuit::CircuitData,
    floor_grid: &mut FloorLandingGrid,
    (accepted_time, origin): (Value, bool),
    hard_min_dt: Value,
    (stop_time, max_step): (Value, Value),
    next_breakpoint: Option<Value>,
) -> Result<(Option<Value>, Option<AnalogEventLanding>, bool), SimulationError> {
    // The HDL lane below answers with the first activation the analog side
    // can see, which the wheel finds by running ahead of this point.
    circuit.run_hdl_ahead(hdl_reach(accepted_time, stop_time, max_step))?;
    // An analog event less than one floor before the next scheduled
    // breakpoint is that breakpoint's instant computed another way
    // ([`crate::numerics::integration::coincides_before`]): no interval
    // separates them, so the event is delivered on the breakpoint. A timer
    // period a hair short of a PULSE period put its target 1e-19 s before the
    // corner, the step to the target left a sliver no step could cross, and
    // the run was snapped onto the corner past the timer instead.
    let analog_event = circuit
        .veriloga_transient_event_time(accepted_time)
        .map_err(SimulationError::Circuit)?;
    // The two discrete lanes have the same exact landing contract as an analog
    // device's event target, and the fold above cannot see either: a shared
    // code model's events and a mixed module's digital queue belong to the
    // discrete half rather than to any analog device. Reaching the stepper
    // only through the breakpoint manager is what made them droppable.
    // `mark_breakpoint_solved` discards every runtime breakpoint within the
    // merge tolerance — ten times `delmin` — of the point just solved, and an
    // activation the accepted point itself scheduled into that window was
    // registered and deleted by the same accepted point. The next attempt had
    // nothing to land on, stepped over a tick the module considered reachable,
    // and the run ended as a missed digital breakpoint over an activation the
    // engine had dropped. Folded in here it is a landing target the stepper
    // owns, so delivering it no longer depends on a tolerance whose job is to
    // merge coincident times rather than to move events.
    //
    // The scheduler answers for both lanes on one rule, which is where the
    // reachability filter and the coupling test now live: see
    // `circuit::ActivationLanes::landing`.
    let lanes = if origin {
        crate::circuit::ActivationLanes::origin_landing(accepted_time)
    } else {
        crate::circuit::ActivationLanes::landing(accepted_time, hard_min_dt)
    };
    let activation = circuit
        .next_activation(lanes)?
        .map(crate::circuit::Activation::seconds);
    let Some(earliest) = analog_event
        .into_iter()
        .chain(activation)
        .reduce(Value::min)
    else {
        return Ok((None, None, false));
    };
    // One instant, one landing. The analog event, the discrete activation and
    // the next breakpoint are folded by the rule the physical clocks are
    // ([`latest_coincident_instant`]): starting from the earliest, the landing
    // is carried onto every later one less than one floor after it, and the
    // step lands on the latest of the run. A coupled code-model event keyed on
    // a tick image a few ulps before a PULSE corner is the corner's instant;
    // landed on the image, the corner was left a sliver behind it, and landed
    // on the corner, an HDL wake read off it was a tick late. Either way one
    // instant took two accepted points, and the later one re-evaluated what
    // the first had caused.
    //
    // The other order — a breakpoint less than one floor *before* a discrete
    // activation — cannot be folded here, because the landing is never moved
    // before an event. The step cut at that breakpoint is carried on to the
    // activation instead, where the breakpoint is solved with it (see the
    // step's `breakpoint_before_activation`). So is a step cut at a breakpoint
    // just before an analog event: an HDL edge on a tick drives a `transition`
    // whose end is a float sum an ulp past the image of the tick it ends on,
    // where the code-model outputs of that tick are keyed and breakpointed,
    // and stopping on the image left the end a sliver no step could cross,
    // whether the fold reached the end from one of those outputs or the
    // output is only a breakpoint, as a dac_bridge ramp's end is.
    let members = [analog_event, activation, next_breakpoint];
    let target = latest_coincident_instant(
        earliest,
        hard_min_dt,
        |_| false,
        |after| {
            Ok(members
                .into_iter()
                .flatten()
                .filter(|member| *member > after)
                .reduce(Value::min))
        },
    )?;
    let landing =
        landed_veriloga_event_time(floor_grid, target, accepted_time, hard_min_dt, stop_time)?;
    let held = analog_event
        .filter(|event| *event <= target)
        .map(|_| circuit.veriloga_event_landing(landing))
        .transpose()
        .map_err(SimulationError::Circuit)?;
    Ok((
        Some(landing),
        held,
        activation.is_some_and(|activation| activation <= target),
    ))
}

/// How far the HDL wheel runs ahead of the point accepted at `accepted_time`
/// to find the next activation the analog side can see: twice the longest step
/// the stepper may take from it, and never past the stop.
///
/// What the wheel reports is a function of this reach and the committed
/// digital state, so a resumed run, which computes it from the same accepted
/// point and the same window, gets the uninterrupted run's answer.
pub(super) fn hdl_reach(accepted_time: Value, stop_time: Value, max_step: Value) -> Value {
    if max_step.is_finite() && max_step > 0.0 {
        (accepted_time + 2.0 * max_step).min(stop_time)
    } else {
        stop_time
    }
}

/// The latest of a run of instants each less than one floor after the one
/// before it, starting from `earliest`.
///
/// Such a run has no analog instant between its members — the solver cannot
/// take an interval shorter than its floor — so it is one instant computed
/// several ways ([`crate::numerics::integration::coincides_before`]), and the
/// landing that serves all of them is the latest: at or after every one, which
/// is all any of them is owed. `next_after` yields the earliest candidate
/// strictly after its argument; `stays` ends the run at a member that may not
/// be carried past.
fn latest_coincident_instant(
    earliest: Value,
    hard_min_dt: Value,
    mut stays: impl FnMut(Value) -> bool,
    mut next_after: impl FnMut(Value) -> Result<Option<Value>, SimulationError>,
) -> Result<Value, SimulationError> {
    let mut landing = earliest;
    while !stays(landing) {
        match next_after(landing)? {
            Some(next)
                if crate::numerics::integration::coincides_before(landing, next, hard_min_dt) =>
            {
                landing = next;
            }
            _ => break,
        }
    }
    Ok(landing)
}

/// One run of consecutive landings on the solver's floor.
///
/// See [`landed_veriloga_event_time`] for why a run of them is a grid rather
/// than a chain. A checkpoint carries the run in progress (`checkpoint`'s
/// `floor_march.rs`), so a resumed run keeps walking the same grid.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FloorMarch {
    /// The accepted time this run started from, and the floor that spaces it.
    /// A floor that moves — Xyce derives its own from the clock — starts a new
    /// run, because the old grid no longer describes the points ahead of it.
    origin: Value,
    hard_min_dt: Value,
    /// How many floor steps from `origin` the latest landing stands.
    steps: Value,
    /// The accepted time that landing was computed from, and the time it
    /// produced. Asking the same question again answers it the same way — the
    /// re-landing after a moved floor, and the refinement path, both ask twice
    /// about one accepted point — while asking from its own answer is the run
    /// continuing, and advances the grid by one step.
    accepted: Value,
    landed: Value,
}

/// The floor grid the current run of landings walks, carried across accepted
/// points by the transient loop and across a checkpoint by its image.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FloorLandingGrid {
    march: Option<FloorMarch>,
}

const VERILOGA_ROOT_STAGNATION_LANDINGS: usize = 4;

/// State that survives a successful landing while the next step may still
/// be part of the same device event. A landing can clip the controller's
/// proposal all the way to the step floor, losing the interrupted width.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EventRestart {
    approach_step: Value,
    root_bound: Option<Value>,
    stagnant_landings: usize,
    probe_at_landing: bool,
}

impl EventRestart {
    fn capture(
        time: Value,
        approach_step: Option<Value>,
        root_bound: Option<Value>,
        stagnant_landings: usize,
        probe_landing: Option<Value>,
    ) -> Option<Self> {
        Some(Self {
            approach_step: approach_step?,
            root_bound: root_bound.filter(|bound| *bound > time),
            // Only the comparison with the threshold affects future cuts.
            stagnant_landings: stagnant_landings.min(VERILOGA_ROOT_STAGNATION_LANDINGS + 1),
            probe_at_landing: probe_landing == Some(time),
        })
    }
}

/// The analog time a scheduled Verilog-A/AMS or shared code-model event lands
/// on.
///
/// # Contract
///
/// The event's own scheduler owns its exact time and its ordering; the analog
/// solver owes it only a timepoint at or after that instant, where instants
/// less than one floor apart are one instant and the timepoint is the latest of
/// them ([`latest_coincident_instant`]). An event whose
/// interval from the accepted time is shorter than the solver's hard minimum
/// step — a `` `timescale 1ps/1fs `` clock, a sub-picosecond `#delay` chained
/// onto an A/D crossing, an activation inside the breakpoint tolerance of one
/// already registered — therefore *lands* at `accepted_time + hard_min_dt`
/// rather than ending the run. Every event inside that window coalesces onto
/// that one analog timepoint, which is what Spectre and AMS Designer do with a
/// schedule finer than the analog resolution, and ordering survives because
/// the discrete queue is drained in tick order while the analog side advances.
///
/// # A run of landings is a grid, not a chain
///
/// A schedule finer than the floor has another activation waiting at every one
/// of the points it lands on, so the accepted points march at the floor for as
/// long as it keeps asking. Deriving each landing from the point before it, and
/// nudging it up until the difference measures at least one floor *by
/// subtraction*, rounds once per landing and always in the same direction. Two
/// things come of that bias, and both end the run over an interval that looks
/// exactly like the floor it is said not to satisfy:
///
/// - the nudge puts the landing a couple of ulps *beyond* one floor, and a
///   module whose own `$bound_step` pins the solver's candidate maximum at the
///   floor has no step that reaches it — one is an ulp short and two overshoot
///   by a whole floor. A re-arming femtosecond timer is refused at its third
///   landing;
/// - over the ten thousand floor points a femtosecond schedule takes to cross
///   a decade the nudges accumulate thousands of ulps, so the last interval to
///   a round `tstop` ends a hair *under* the floor, which
///   [`breakpoints::fit_model_interval`] refuses as an unreachable mandatory
///   time.
///
/// Both are the chain rather than the rounding, so consecutive landings are
/// points on one grid instead: `origin + k * hard_min`, where `origin` is the
/// accepted time the run started from and `k` counts the landings since. Each
/// carries the single rounding of its own multiply-add and none of its
/// predecessors', so a run of any length stays within an ulp of the grid it
/// started on, and a round `tstop` stays reachable from it.
///
/// Nothing is nudged, in either direction. The interval between two
/// neighbouring grid points measures a hair either side of `hard_min`, and both
/// sides are what [`breakpoints::fit_model_interval`] fits at the floor by the
/// rule it documents for a mandatory time one floor away. Paying that is not
/// optional: requiring every landing to clear the floor by subtraction forces
/// the k-th one to be at least `origin + k * hard_min` *plus* one round-up per
/// step, which is the drift itself.
///
/// A landing that would leave less than one floor before `stop_time` lands on
/// `stop_time`. The sliver it would otherwise leave behind is an interval the
/// solver cannot take, and the horizon is then refused as a mandatory time the
/// run cannot integrate to — over a gap the landing itself created. The horizon
/// is at or after the event, which is all the schedule is owed. Pass an
/// infinite `stop_time` where there is no horizon to respect.
///
/// The only refusal left is a hard minimum that is not a usable interval,
/// because there is then no instant to land on. A non-finite or
/// non-strictly-later target is refused upstream, by the device that produced
/// it, where the diagnostic can name the instance.
fn landed_veriloga_event_time(
    floor_grid: &mut FloorLandingGrid,
    target: Value,
    accepted_time: Value,
    hard_min_dt: Value,
    stop_time: Value,
) -> Result<Value, SimulationError> {
    if !hard_min_dt.is_finite() || hard_min_dt <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Verilog-A event scheduling received invalid solver hard minimum {hard_min_dt}"
        )));
    }
    if target - accepted_time >= hard_min_dt {
        return Ok(coalesced_with_horizon(target, stop_time, hard_min_dt));
    }
    let resumed = floor_grid
        .march
        .filter(|march| march.hard_min_dt == hard_min_dt)
        .and_then(|march| {
            if accepted_time == march.accepted {
                Some((march.origin, march.steps))
            } else if accepted_time == march.landed {
                Some((march.origin, march.steps + 1.0))
            } else {
                None
            }
        })
        .and_then(|(origin, steps)| {
            let landed = origin + steps * hard_min_dt;
            // The grid has to still describe this point: one floor step away
            // from the accepted time, give or take the rounding of the two grid
            // points either side of it. A grid that no longer does — `steps`
            // beyond the precision of the clock it is added to — is abandoned
            // rather than trusted.
            (landed.is_finite()
                && landed > accepted_time
                && landed - accepted_time <= 2.0 * hard_min_dt)
                .then_some((origin, steps, landed))
        });
    let (origin, steps, mut landed) = resumed.unwrap_or_else(|| {
        let landed = accepted_time + hard_min_dt;
        // A floor smaller than an ulp of the clock rounds straight back to the
        // accepted time, and one step up is then the only strictly later
        // instant there is to land on.
        let landed = if landed > accepted_time {
            landed
        } else {
            accepted_time.next_up()
        };
        (accepted_time, 1.0, landed)
    });
    landed = coalesced_with_horizon(landed, stop_time, hard_min_dt);
    floor_grid.march = Some(FloorMarch {
        origin,
        hard_min_dt,
        steps,
        accepted: accepted_time,
        landed,
    });
    Ok(landed)
}

/// A landing less than one floor before the horizon lands on it.
///
/// Whatever produced the landing — an event clock far enough ahead to take as
/// is, or a floor-grid point — the sliver it would leave before `stop_time` is
/// an interval the solver cannot take. The common case is not a near miss but
/// one instant computed twice: `.tran 1n 100n` parses its stop time as
/// `100 * 1e-9`, one ulp above the double nearest 100 ns, while a 10 ns
/// `always` clock's tenth tick converts to that nearest double. Landing the
/// event on the horizon keeps the analog point at or after the event, which is
/// all the schedule is owed, and makes the horizon the event's point: the tick
/// is processed there and the run ends there. This is
/// [`crate::numerics::integration::coincides_before`], the rule every
/// scheduler shares.
fn coalesced_with_horizon(landed: Value, stop_time: Value, hard_min_dt: Value) -> Value {
    if crate::numerics::integration::coincides_before(landed, stop_time, hard_min_dt) {
        stop_time
    } else {
        landed
    }
}

/// The solver's hard minimum at an accepted clock: the timestep policy's and the
/// models' floors, never below what the clock resolves there
/// ([`crate::numerics::integration::clock_resolution`]).
fn hard_min_at_clock(policy_min_dt: Value, model_min_dt: Value, time: Value) -> Value {
    policy_min_dt
        .max(model_min_dt)
        .max(crate::numerics::integration::clock_resolution(time))
}

/// Raise the floor `own` of the timestep policy and the models as the clock of an
/// accepted point needs it.
///
/// A floor fixed when the run started falls below what the clock resolves once
/// the clock is large against the maximum step (`clock_resolution`); from there
/// the floor moves with the clock's binade, as the startup floor was taken at
/// the run's first time. It is raised as each point is accepted, so the floor
/// at an accepted point, which its checkpoint carries in the mixed modules'
/// copy, is the one a run resumed from that point starts with. Xyce's floor
/// already spans ten machine epsilons of the clock and does not come here.
fn raise_floor_to_accepted_clock(
    own: Value,
    time: Value,
    timestep: &mut TimestepController,
    circuit: &mut crate::circuit::CircuitData,
    breakpoints: &mut BreakpointManager,
) {
    let floor = hard_min_at_clock(own, 0.0, time);
    if floor > timestep.hard_min_dt() {
        timestep.set_hard_min_dt(floor);
        circuit.set_analog_step_floor(timestep.hard_min_dt());
        breakpoints.set_step_floor(timestep.hard_min_dt());
    }
}

/// Tell every code model what it counts as the current instant in the attempt
/// about to start: an instant no further ahead than the schedule lands a step
/// early, or than the solver floor lets a step reach
/// ([`crate::numerics::integration::code_model_coincidence`]).
///
/// The floor is the one the scheduler was last told
/// (`CircuitData::set_analog_step_floor`), the same value the coupled event
/// queue's tick lattice and every mixed module's missed-breakpoint guard are
/// built from, so the window and the lattice can never disagree about it. It
/// is the attempt's own, fixed for its trial and acceptance evaluations alike,
/// so one instant gets one answer from both.
fn publish_code_model_coincidence(
    circuit: &mut crate::circuit::CircuitData,
    breakpoints: &BreakpointManager,
) {
    let floor = circuit.scheduler.analog_step_floor();
    circuit.set_code_model_coincidence(crate::numerics::integration::code_model_coincidence(
        floor,
        breakpoints.merge_tolerance(),
    ));
}

/// A Verilog-A step bound, carried onto the instant its event was reconciled
/// onto.
///
/// A device bounds the next step so that it ends on the device's own next
/// event — a timer, a `zi_*` sample, a transition corner — measured from the
/// accepted time. The stepper takes that event as its pending event and
/// reconciles it with the stop time ([`landed_veriloga_event_time`]): the
/// twentieth sample of a 1 µs `zi_nd` filter, `20 * 1e-6`, rounds one ulp
/// below a `2e-5` stop time and is delivered at the stop time. A bound still
/// aimed at the unreconciled instant ends one ulp short of where the step has
/// to land, and the breakpoint schedule then equalizes every step against it —
/// the step is less than the interval and more than half of it, so it takes
/// half — until the interval is under two floors and no step can cross it.
///
/// So a bound whose instant is less than one floor before `event`, the
/// pending event as reconciled, aims at `event` instead. It widens by less
/// than one floor, only to the instant the step is cut to anyway. A bound with
/// no event behind it, a `$bound_step`, keeps its width: a march at the floor
/// under it reaches the stop time by `fit_model_interval`'s floor count.
fn reconciled_model_bound(
    accepted_time: Value,
    bound: Value,
    event: Option<Value>,
    hard_min_dt: Value,
) -> Value {
    match event {
        Some(event)
            if crate::numerics::integration::coincides_before(
                accepted_time + bound,
                event,
                hard_min_dt,
            ) =>
        {
            (event - accepted_time).max(bound)
        }
        _ => bound,
    }
}

/// The clock a physical source, delay or line event lands on.
///
/// Physical clocks are exact, and the solver lands on each one; but two owners
/// can compute one instant two ways. BUG 662's pulse corner at `25n + 0.1n` and
/// its line arrival at `5.1n + 10n + 10n` are one ulp apart: landing on the
/// first leaves the second a sliver no interval can reach. So the landing is
/// carried, by [`crate::numerics::integration::coincides_before`], onto every
/// later physical clock less than one floor after it, and the events it passes
/// are processed there with it (`PhysicalEventOrders::FromCauses` takes the
/// first of them). Two transistors whose excess-phase delays differ, or one
/// whose delayed event meets a source corner, make such pairs as lines do.
/// The device reads its own arrival on the side it arrives from
/// (`bjt::arrival::incoming_clocks`), so what the later landing changes is the
/// delayed current's move over less than one floor.
///
/// A clock less than one floor after the accepted point has no interval of its
/// own either: a transistor whose delay is under the floor receives its event
/// that close. It lands where a device's own scheduled event does
/// ([`landed_veriloga_event_time`]), one floor on.
///
/// `next_after` yields the earliest physical clock strictly after its
/// argument. A landing less than one floor before `stop_time` lands on it
/// ([`coalesced_with_horizon`]), as the breakpoint schedule's own copy of that
/// clock does (`BreakpointManager::reconcile_onto_stop`).
fn physical_event_landing(
    earliest: Value,
    accepted_time: Value,
    floor_grid: &mut FloorLandingGrid,
    hard_min_dt: Value,
    stop_time: Value,
    mut next_after: impl FnMut(Value) -> Result<Option<Value>, SimulationError>,
) -> Result<PhysicalLanding, SimulationError> {
    let mut time = latest_coincident_instant(earliest, hard_min_dt, |_| false, &mut next_after)?;
    if time - accepted_time < hard_min_dt {
        let landed =
            landed_veriloga_event_time(floor_grid, time, accepted_time, hard_min_dt, stop_time)?;
        time = latest_coincident_instant(landed, hard_min_dt, |_| false, &mut next_after)?;
    }
    Ok(PhysicalLanding {
        from: earliest,
        time: coalesced_with_horizon(time, stop_time, hard_min_dt),
    })
}

/// Where a run of physical clocks lands: the first of them, and the timepoint
/// that serves them all.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PhysicalLanding {
    from: Value,
    time: Value,
}

/// How many consecutive accepted points may advance by no more than the
/// solver's hard minimum, against a schedule that is still asking for the next
/// one inside that same window, before the run says so.
///
/// "A schedule" is any of the three the stepper lands points for, because they
/// pin it the same way and the bound may not depend on which one is asking: a
/// Verilog-A/AMS instance, a code model sharing an event net with one, and a
/// generated built-in device's timer. One count, one message, and the subject
/// named as the kind of thing it is
/// (`CircuitData::veriloga_scheduled_activation`).
///
/// A digital schedule finer than the analog solver's minimum step is legal:
/// [`landed_veriloga_event_time`] coalesces such an activation onto
/// `accepted + hard_min`, and a free-running discrete process reaches the
/// stepper as runtime breakpoints it snaps to. Either way the accepted point
/// moves the clock by at most one hard minimum. What neither contract can
/// decide on its own is a module that issues another activation from every one
/// of those points: progress is then pinned at the floor for the rest of the
/// interval, which under a millisecond maximum step (`delmin = 1e-14`s) is
/// 1e14 accepted points per second of simulated time.
///
/// So the run of such points is counted: reported at a length no genuine
/// schedule reaches by accident, and refused at sixteen times that instead of
/// spending the rest of the analysis proving it. There is no `.options` knob
/// for the thresholds, because there is no existing one for a guard of this
/// kind — the floor-`dt` livelock streak beside it is a constant too.
///
/// The lever the diagnostic names first is the requested maximum timestep,
/// because the minimum is derived from it (`delmin = 1e-11 * tmax`) and every
/// configuration this guard can reach has a `tmax` far above the interval
/// being analysed. Widening the module's finest delay past the resulting
/// minimum, or shortening the interval, are the other two, and the message
/// names them in that order.
const SUB_MINIMUM_ACTIVATION_REPORT: usize = 1024;
const SUB_MINIMUM_ACTIVATION_REFUSE: usize = SUB_MINIMUM_ACTIVATION_REPORT * 16;

/// Whether an accepted interval is one the solver cannot subdivide.
///
/// [`landed_veriloga_event_time`] lands on a floor grid whose points sit a
/// rounding step either side of the floor, and a snapped breakpoint does the
/// same, so the comparison carries a relative slack — far tighter than the
/// next interval of any schedule that is making progress, which is what keeps
/// a merely dense cadence out of the count.
fn interval_is_within_solver_floor(interval: Value, hard_min_dt: Value) -> bool {
    const SLACK: Value = 1.0e-9;
    interval.is_finite() && hard_min_dt > 0.0 && interval <= hard_min_dt * (1.0 + SLACK)
}

/// Fold one accepted point into the sub-minimum activation streak.
///
/// The streak is *consecutive*: one accepted point the solver could resolve —
/// a coarser gap in the schedule, an interval the controller was allowed to
/// grow into — ends the run and starts the count again, because progress at
/// any width above the floor means the analysis still reaches `tstop`.
const fn sub_minimum_activation_streak_after(previous: usize, sub_minimum: bool) -> usize {
    if sub_minimum {
        previous.saturating_add(1)
    } else {
        0
    }
}

/// What a Verilog-A/AMS schedule says about one accepted transient point.
#[derive(Clone, Copy)]
struct AcceptedPointSchedule {
    /// A module has an activation queued close enough to this point that the
    /// schedule, not the controller's own truncation feedback, is what sets
    /// the width of the steps around it.
    paced: bool,
    /// That schedule was pacing this point *and* the point failed to advance
    /// past the floor, so the point after it can do no better.
    held_at_floor: bool,
    /// The queued activation is itself at or inside the floor, which is the
    /// difference between "this module schedules faster than the solver can
    /// step" and "this point was pinned at the minimum with a module waiting".
    /// It decides which of those the diagnostic says; it does not decide
    /// whether the point is counted.
    schedule_within_floor: bool,
}

/// Read one accepted point against the schedule that is driving it.
///
/// `paced` deliberately uses the floor-`dt` livelock detector's own ceiling
/// rather than the hard minimum: that detector asks whether the controller
/// chose the floor and its own feedback pins it there, and a discrete
/// activation anywhere inside the ceiling it measures against means the width
/// was not the controller's to choose. Under a millisecond maximum step the
/// ceiling is 640 fs, so an ordinary picosecond-scale digital cadence is
/// entirely inside it — and used to fail as an ill-conditioned circuit.
///
/// `held_at_floor` reads the *realized advance* of a paced point, and that is
/// deliberately the same population the livelock detector stands aside from:
/// every point one guard drops, the other picks up. The point moved the
/// transient clock by no more than the hard minimum — a landed event coalesced
/// onto the floor, or a snapped digital breakpoint the controller stepped past
/// and was pulled back to — while a schedule was setting its width. Keying on
/// the advance rather than on the next interval is what closes the window
/// between the two guards: a cadence between the floor and the detector's
/// ceiling used to be excluded from the livelock streak for being paced and
/// from this count for being coarser than the floor, and a stepper the analog
/// side had pinned at the minimum underneath it was then bounded by neither.
///
/// A paced point that *does* advance past the floor is progress and is not
/// counted, which is what keeps an ordinary fine schedule out of the count: a
/// picosecond clock under a nanosecond maximum step, or a femtosecond
/// follow-up chained onto one analog crossing.
fn accepted_point_schedule(
    circuit: &crate::circuit::CircuitData,
    step_started_at: Value,
    accepted_time: Value,
    hard_min_dt: Value,
    livelock_dt_ceiling: Value,
) -> AcceptedPointSchedule {
    let Some((_, next_activation)) = circuit.veriloga_scheduled_activation(accepted_time) else {
        return AcceptedPointSchedule {
            paced: false,
            held_at_floor: false,
            schedule_within_floor: false,
        };
    };
    accepted_point_schedule_of(
        next_activation - accepted_time,
        accepted_time - step_started_at,
        hard_min_dt,
        livelock_dt_ceiling,
    )
}

/// [`accepted_point_schedule`]'s decision, separated from the circuit query
/// that supplies its two intervals so the seam between the guards can be read
/// — and tested — without building a mixed circuit.
fn accepted_point_schedule_of(
    interval: Value,
    advance: Value,
    hard_min_dt: Value,
    livelock_dt_ceiling: Value,
) -> AcceptedPointSchedule {
    let paced = interval.is_finite() && interval <= livelock_dt_ceiling;
    AcceptedPointSchedule {
        paced,
        held_at_floor: paced && interval_is_within_solver_floor(advance, hard_min_dt),
        schedule_within_floor: interval_is_within_solver_floor(interval, hard_min_dt),
    }
}

#[inline]
const fn accepted_step_hits_breakpoint(
    landed_device_event: bool,
    solver_landed_on_breakpoint: bool,
    scheduled_breakpoint: bool,
) -> bool {
    landed_device_event || solver_landed_on_breakpoint || scheduled_breakpoint
}

#[inline]
const fn xyce_allows_order_two(max_order: u8) -> bool {
    max_order == 2
}

/// A sanitized finite NOX candidate still has a well-defined candidate
/// difference. A non-finite linear solution does not: carry an explicit
/// failure sentinel into the next ordered status pass instead of reusing a
/// stale norm from the preceding iterate.
#[inline]
fn xyce_nox_recovered_update_norm(
    had_nonfinite_solution: bool,
    candidate_difference_norm: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    if had_nonfinite_solution {
        Some(Value::INFINITY)
    } else {
        candidate_difference_norm()
    }
}

/// Terminal error for a timepoint whose whole recovery budget was spent
/// rejecting non-finite device trials.
///
/// The rejection itself is silent by design, so this is the only place the
/// user learns which instance, which operator and which terminal voltages
/// defeated the step; the device's own diagnostic is carried through verbatim.
fn exhausted_nonfinite_trial_error(failure: (String, Value, Value)) -> SimulationError {
    let (detail, time, dt) = failure;
    SimulationError::Circuit(format!(
        "Transient recovery exhausted at t={time:.6e} (last rejected step dt={dt:.3e}): {detail}"
    ))
}

/// The failure a timepoint reports once its recovery budget is gone.
///
/// `nonconvergence` is what the attempt that ended the step did: it spent its
/// Newton budget without converging. `carried` is the last non-finite trial
/// anything rejected at this timepoint and `rejected_this_attempt` says
/// whether that was this same attempt.
///
/// The attempt that ended the step owns the headline either way -- Spectre
/// reports the step that failed, not the one before it. A non-finite trial the
/// earlier, larger steps walked away from is appended as context instead,
/// because an iteration count alone hides that the step spent its retries
/// against a domain edge rather than against a stiff but evaluable system.
/// The failure stays a convergence failure with its own iteration count: the
/// context is added to it, not wrapped around it.
fn exhausted_step_failure(
    nonconvergence: SimulationError,
    rejected_this_attempt: bool,
    carried: Option<(String, Value, Value)>,
) -> SimulationError {
    match carried {
        Some(failure) if rejected_this_attempt => exhausted_nonfinite_trial_error(failure),
        Some((detail, time, dt)) => nonconvergence.with_convergence_context(&format!(
            "an earlier attempt at this timepoint (t={time:.6e}, dt={dt:.3e}) rejected a non-finite device trial: {detail}"
        )),
        None => nonconvergence,
    }
}

/// The value `net` held before `edge` in the run's accepted digital traces,
/// which is what a terminal failure names an edge's starting value from.
fn digital_value_before(
    traces: &[crate::analysis::transient::DigitalTrace],
    net: &str,
    edge: Value,
) -> Option<crate::xspice::DigitalValue> {
    traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(net))?
        .points
        .iter()
        .rev()
        .find(|point| point.time < edge)
        .map(|point| point.value)
}

/// A terminal transient convergence failure at `time`, with what the
/// boundary shows about it: the mixed instances' rejected-probe switching,
/// and the accepted edge it followed when there is one (see
/// `CircuitData::boundary_edge_before_failure`), whose earlier value
/// `traces` records. Any other error is unchanged.
fn annotate_terminal_convergence_failure(
    circuit: &crate::circuit::CircuitData,
    error: SimulationError,
    time: Value,
    step: Value,
    traces: &[crate::analysis::transient::DigitalTrace],
) -> SimulationError {
    if !error.is_convergence_failure() {
        return error;
    }
    let error = match circuit.switch_with_no_consistent_state() {
        Some(switch) => error.with_convergence_context(&format!(
            "switch {switch} has no consistent state at t={time:.6e} s: with the state it held, \
             the step's solution carries its control past the threshold that changes it, and \
             changed, back past the other one, so it chatters across its whole band"
        )),
        None => error,
    };
    let edge = circuit.boundary_edge_before_failure(time, step, &|net, edge| {
        digital_value_before(traces, net, edge)
    });
    // After an edge one switch is evidence; without one it takes a run.
    #[cfg(feature = "veriloga")]
    let error = circuit.annotate_mixed_convergence_failure(error, time, edge.is_some());
    match edge {
        Some(edge) => error.with_convergence_context(&edge),
        None => error,
    }
}

/// Why a transient trial iterate failed in a way a smaller step can repair,
/// or `None` when the failure has to end the run.
///
/// Two failures belong to the iterate rather than to the circuit: a device
/// that refused a non-finite evaluation, and an assembled system that left
/// the finite range, which the matrix reports as [`SolverError::Overflow`]
/// (a diverging Newton iterate whose device currents or correction residual
/// overflow). Both are rejected like a singular trial solve: the step is
/// cut and retried, and only an exhausted retry budget reports them.
///
/// [`SolverError::Overflow`]: crate::solver::SolverError::Overflow
fn rejectable_trial_detail(error: &SimulationError) -> Option<String> {
    match error {
        SimulationError::Solver(crate::solver::SolverError::Overflow) => Some(error.to_string()),
        _ => error.nonfinite_trial_detail().map(str::to_owned),
    }
}

/// A rescue whose trial could not be evaluated finitely has not rescued the
/// step: it rejected its own trial, and the caller's dt cut is the next move.
/// Any other rescue failure still ends the run.
fn rescued_or_rejected_nonfinite(
    rescue: Result<Option<Vec<Value>>, SimulationError>,
) -> Result<Option<Vec<Value>>, SimulationError> {
    match rescue {
        Err(error) if rejectable_trial_detail(&error).is_some() => Ok(None),
        other => other,
    }
}

fn capture_direct_xyce_histories(
    circuit: &crate::circuit::CircuitData,
    solution: &[Value],
    time: Value,
    vectors: &mut crate::circuit::dae::XyceDaeVectors,
    q_candidate: &mut [Value],
    static_candidate: &mut [Value],
) -> Result<(), String> {
    circuit.load_direct_xyce_level2_core_dae(solution, time, 0.0, vectors)?;
    if q_candidate.len() != vectors.q().len() || static_candidate.len() != vectors.f().len() {
        return Err("direct Xyce history scratch has the wrong dimension".into());
    }
    q_candidate.copy_from_slice(vectors.q());
    for ((static_value, &f), &b) in static_candidate
        .iter_mut()
        .zip(vectors.f())
        .zip(vectors.b())
    {
        *static_value = f - b;
        if !static_value.is_finite() {
            return Err("direct Xyce accepted F-B history is non-finite".into());
        }
    }
    Ok(())
}

#[derive(Clone)]
enum TransientMeritRollback {
    ClassicMosOnly(Vec<crate::device::mosfet::MosfetNonlinearState>),
    Full {
        state: crate::circuit::NonlinearDeviceStateSnapshot,
        cached_vbic: Vec<Option<BjtChargeSnapshot>>,
    },
}

fn restore_transient_merit_rollback(
    circuit: &mut crate::circuit::CircuitData,
    vbic_snapshot_cache: &mut [Option<BjtChargeSnapshot>],
    rollback: &TransientMeritRollback,
) {
    match rollback {
        TransientMeritRollback::ClassicMosOnly(states) => {
            debug_assert!(circuit.has_classic_mos_only_transient_nonlinearity());
            debug_assert!(vbic_snapshot_cache.is_empty());
            circuit.mosfets.restore_nonlinear_state(states.clone());
        }
        TransientMeritRollback::Full { state, cached_vbic } => {
            if circuit.has_xyce_core_inductors() {
                // Xyce's MutIndNonLin2 has no rejectStep callback: its pending
                // MagVarUpdate remains part of the trial state while a nonlinear
                // search backs up. Preserve that carry across RSpice's merit rollback
                // as well, so the globalization path has the same device lifecycle as
                // the canonical Xyce solve.
                circuit.restore_nonlinear_state_preserving_xyce_core_level2_carry(state.clone());
            } else {
                circuit.restore_nonlinear_state(state.clone());
            }
            vbic_snapshot_cache.clone_from_slice(cached_vbic);
        }
    }
}

fn capture_transient_merit_rollback(
    circuit: &crate::circuit::CircuitData,
    vbic_snapshot_cache: &[Option<BjtChargeSnapshot>],
    classic_mos_only: bool,
    rollback: &mut Option<TransientMeritRollback>,
) {
    if classic_mos_only {
        debug_assert!(circuit.has_classic_mos_only_transient_nonlinearity());
        debug_assert!(vbic_snapshot_cache.is_empty());
        if let Some(TransientMeritRollback::ClassicMosOnly(states)) = rollback.as_mut() {
            circuit.mosfets.nonlinear_state_snapshot_into(states);
        } else {
            *rollback = Some(TransientMeritRollback::ClassicMosOnly(
                circuit.mosfets.nonlinear_state_snapshot(),
            ));
        }
    } else if let Some(TransientMeritRollback::Full { state, cached_vbic }) = rollback.as_mut() {
        circuit.refresh_transient_trial_state_snapshot(state);
        cached_vbic.clear();
        cached_vbic.extend_from_slice(vbic_snapshot_cache);
    } else {
        *rollback = Some(TransientMeritRollback::Full {
            state: circuit.transient_trial_state_snapshot(),
            cached_vbic: vbic_snapshot_cache.to_vec(),
        });
    }
}

use breakpoints::DynamicBreakpointSink;
pub(in crate::engine) use breakpoints::{BreakpointWindow, SourceBreakpointGeometry};
pub(in crate::engine) use checkpoint::CheckpointState;
use checkpoint::{AcceptedTransientRuntime, CheckpointIdentity, CheckpointIntegrationState};
use state_advanced_mos::Bsim4ChargeState;
pub(in crate::engine) use state_advanced_mos::Bsim4CompanionStep;
use state_commit::{AcceptedReactiveSnapshots, AcceptedReactiveStep, ReactiveBreakpointScheduling};
use state_recovery::{ForceAcceptLimits, SourceActivityRecovery};
use step_control::StepBiasFloors;

mod acceptance;
mod breakpoints;
mod result_rows;
pub(in crate::engine) use result_rows::SavedDeviceOps;
use result_rows::{TransientRowLayout, TransientRows};
mod row_sources;
use row_sources::{RowPoint, RowSources};
mod conduction_change;
mod current_limits;
mod impulses;
mod left_limit;
mod sink_events;
// Exact source-root ownership is prepared separately from the ordinary
// controller; main physical-event dispatch is integrated after propagation.
mod checkpoint;
mod checkpoint_stop;
mod checkpoint_stream;
pub(in crate::engine) mod control_stop;
pub use checkpoint_stream::{
    TransientCheckpointObserver, TransientCheckpointStart, TransientCheckpointStream,
};
mod companion_stamps;
pub(super) mod source_events;
use companion_stamps::{BreakpointLanding, LandingClock, TwoTerminalStampSlots};
mod charge_event;
mod charge_stamper;
mod periodic_endpoint;
mod phase_step;
pub(in crate::engine) use charge_stamper::StaticMatrixChargeStamper;
mod damped_status;
pub(in crate::engine) mod device_noise;
mod globalization;
pub(in crate::engine) mod noise;
mod nox_status;
mod rescue;
mod residual;
#[doc(hidden)]
pub use residual::set_behavioral_rounding_floor;
mod restart;
mod startup;
mod state;
use crate::circuit::XspiceCompanionPolicy;
use state::TransientDeviceHistories;
pub(in crate::engine) use state::{ReactiveHistorySeed, TransientCompanionStamp};
mod xyce_dae;
use state::{AcceptedJunctionHistoryRestart, MosfetGateCompanionCharges};
mod behavioral_load;
mod bipolar_load;
mod bsim4_load;
mod carried_error;
mod channel_load;
#[cfg(feature = "veriloga")]
mod derivative_chains;
mod energy_ledger;
mod interpolant;
mod load_rows;
mod network_load;
mod quiet_step;
mod state_advanced_mos;
use bsim4_load::{Bsim4Charges, Bsim4TransientLoad};
use network_load::{DeviceHistories, Junction, NetworkLoad};
use quiet_step::{QuietPoint, QuietRun, QuietState, QuietSteps};
pub(in crate::engine) mod state_capture;
mod state_commit;
mod state_recovery;
mod state_transmission_lines;
mod steady_state;
mod step_control;
mod step_proposal;
pub(in crate::engine) mod switch_crossing;
mod transistor_load;
mod trapezoid_step;
mod vdmos_load;
mod wave_out;
use carried_error::CarriedErrors;
#[cfg(feature = "veriloga")]
pub(in crate::engine) use derivative_chains::third_derivatives;
use step_proposal::{
    PhysicalStepWindow, StepProposal, XYCE_FINISH_TOLERANCE, canonical_transient_step_time,
    canonical_transient_step_time_with_device_event, fit_physical_event_approach,
    fit_roundoff_stop_approach, transient_horizon_reached,
};
use trapezoid_step::TrapezoidStep;
mod truncation;
use truncation::{
    NgspiceChargeTruncationContext, NgspiceTruncationTolerances, TruncationStep, VoltageLteConfig,
};
mod bjt;
use bjt::{BjtChargeStep, BjtPredictorHistory};

pub use self::{
    checkpoint::{
        DEFAULT_MAX_CHECKPOINT_BYTES, TransientCheckpoint, TransientCheckpointBlocker,
        TransientCheckpointBlockerSource, TransientCheckpointCapability,
        TransientCheckpointEncoding, netlist_fingerprint,
    },
    restart::{
        XYCE_RESTART_SCHEDULE_TOLERANCE, XyceRestartJobPlan, XyceRestartPlanError,
        xyce_restart_schedule_is_due,
    },
};
pub use checkpoint::TransientFftHistory;
use checkpoint::{
    AcceptedIntegrationRuntime, AcceptedIntegrationRuntimeCapture,
    AcceptedIntegrationRuntimeCheckpoint, AcceptedIntegrationRuntimeTarget,
    ProposedIntegrationContinuation, RestartNormalizedIntegrationRuntimeCapture,
    RestartNormalizedIntegrationRuntimeCheckpoint, ValidatedAcceptedIntegrationRuntime,
};
pub(crate) use checkpoint::{
    netlist_checkpoint_identity, restart_checkpoint_identity, simulation_checkpoint_identity,
};
pub use fft::{
    TransientFftStream, transient_fft_window_coefficient_with_alpha,
    transient_fft_window_coherent_gain_with_alpha,
};

mod mosfet;
use mosfet::MosfetHistoryStep;
mod history;
use history::*;
pub(in crate::engine) use history::{
    AcceptedJunctionHistories, BjtTransientHistory, Bsim3TransientHistory, Bsim4TransientHistory,
    JfetTransientHistory, MosfetPeriodicChargeIncrements, MosfetTransientHistory,
    VdmosTransientHistory,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DerivedTransientBranchCurrent {
    kind: DerivedTransientBranchCurrentKind,
    index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeValidation {
    ExactNetlist,
    AuthoredRestart,
}

/// Whether the public caller retains the final checkpoint returned by the
/// shared transient integration body. Plain and scheduled runs discard this
/// implementation artifact; checkpointed and resumed runs expose it as part
/// of their result and therefore charge it to the retained-value policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinalCheckpointRetention {
    Discarded,
    Retained,
}

impl FinalCheckpointRetention {
    const fn is_retained(self) -> bool {
        matches!(self, Self::Retained)
    }
}

/// One checkpoint emitted by a nominal restart-save schedule.
///
/// Xyce evaluates restart saves after accepted steps. `nominal_time` is the
/// due time used in the filename, while `checkpoint.time` is the first
/// accepted solver time for which `nominal_time - checkpoint.time <=
/// XYCE_RESTART_SCHEDULE_TOLERANCE`. It may precede the nominal time by at
/// most that tolerance or follow it by an unconstrained accepted-step gap.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledTransientCheckpoint {
    pub nominal_time: Value,
    pub checkpoint: TransientCheckpoint,
}

/// How a checkpointed or resumed transient ended.
///
/// A run that reaches its stop time ends with the checkpoint a later resume
/// extends it from. A model that ends the run first, with `$finish`, `$stop`
/// or `$fatal`, completes it at that point instead, as it completes a plain
/// run: nothing is left to resume, so no checkpoint is taken after the
/// finish. Checkpoints published before it stay valid, and a resume from one
/// reproduces the finish. A `$fatal`'s own record is what fails such a run.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "returned once, by value, as the checkpoint itself was"
)]
pub enum TransientEnd {
    /// The run reached its stop time; resuming this checkpoint extends it.
    Checkpoint(TransientCheckpoint),
    /// The design finished the run: who, where and at which accepted point.
    Finished(crate::ModelFinish),
}

impl TransientEnd {
    /// The checkpoint that extends the run, or, for a run the design
    /// finished, the refusal any resume of it gives.
    pub fn into_checkpoint(self) -> Result<TransientCheckpoint, SimulationError> {
        match self {
            Self::Checkpoint(checkpoint) => Ok(checkpoint),
            Self::Finished(finish) => Err(finished_run_refusal(&finish)),
        }
    }
}

/// A finished run has no continuation: the refusal names when it ended.
fn finished_run_refusal(finish: &crate::ModelFinish) -> SimulationError {
    let at = match finish.point {
        crate::ModelFinishPoint::Transient { time } => format!("at {time:e} s"),
        _ => "before its first time step".to_string(),
    };
    SimulationError::Circuit(format!(
        "the run already finished {at}; there is nothing left to resume ({finish})"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DerivedTransientBranchCurrentKind {
    LinearResistor,
    LinearCapacitor,
    IndependentCurrentSource,
    VoltageControlledCurrentSource,
    CurrentControlledCurrentSource,
    NativeDiode,
    /// `I(x1)` of a Verilog-A instance read from its first terminal's meter.
    VerilogATerminalMeter,
    /// A meter's current under one of its labels (`I(x1:iout)`), by the
    /// label's index in `veriloga_terminal_labels`.
    VerilogATerminalLabel,
    #[cfg(feature = "veriloga-builtins-base")]
    GeneratedVerilogA,
    XyceMemristor,
    BehavioralCurrentSource,
    VoltageSwitch,
    CurrentSwitch,
    GenericSwitch,
}

/// Immutable storage projection compiled once before transient integration.
///
/// `TransientResult` retains its topology-aligned outer vectors so public node
/// and branch indices remain stable. An unselected channel is represented by
/// an empty inner vector and therefore costs no per-point memory or append
/// traffic.
#[derive(Debug)]
/// The accepted point one transient sample is recorded at.
#[derive(Clone, Copy)]
struct TransientSample<'a> {
    solution: &'a [Value],
    num_nodes: usize,
    time: Value,
    step_size: Value,
}

/// The extra series that sample is assembled from.
#[derive(Clone, Copy)]
struct TransientSampleSources<'a> {
    /// The side used by the equations that supplied this sample. A published
    /// source lookup alone can be the other side of a PWL jump.
    source_side: SourceTimeSide,
    mosfet_history: &'a MosfetTransientHistory,
    jfet_history: &'a JfetTransientHistory,
    bjt_history: &'a BjtTransientHistory,
    diode_history: &'a DiodeTransientHistory,
    charges: ChargeHistories<'a>,
}

/// The accepted charge histories of the families whose terminal currents the energy ledger reads
/// off their own stamps.
#[derive(Clone, Copy)]
struct ChargeHistories<'a> {
    vdmos: &'a VdmosTransientHistory,
    b3soi: &'a B3SoiTransientHistory,
    bsim3: &'a Bsim3TransientHistory,
    bsim4: &'a Bsim4TransientHistory,
}

/// How much of it the run asked to keep.
#[derive(Clone, Copy)]
struct TransientCaptureRequest<'a> {
    row_sources: &'a RowSources,
    current_limits: &'a [current_limits::CurrentLimit],
    record_device_op_traces: bool,
    saved_device_ops: Option<&'a SavedDeviceOps<'a>>,
    capture: &'a TransientCapturePlan,
    integral_trace: Option<&'a std::cell::RefCell<TransientIntegralTrace>>,
    /// The run's `.WAVE` files, which take every accepted point.
    waves: Option<&'a std::cell::RefCell<wave_out::WaveOutputs>>,
}

/// The run-lifetime buffers an accepted point's event state is taken into.
///
/// The snapshot and journal vectors retain their capacity across accepted
/// points, and the index maps grow only when a node first appears.
struct TransientEventCapture<'a> {
    changes: &'a mut Vec<crate::abort_signal::TransientEventChange>,
    points: &'a mut Vec<crate::xspice::event_trace::EventTracePoint>,
    /// Whether this run records event traces at all.
    record_traces: bool,
    /// Committed digital values of the accepted point, refilled per point.
    digital_snapshot: &'a mut Vec<(crate::NodeId, crate::xspice::DigitalValue)>,
    /// The same digital state as the event codes the sample hook publishes,
    /// refilled per point from `digital_snapshot`.
    digital_event_codes: &'a mut Vec<(crate::NodeId, DigitalEventCode)>,
    /// Committed real event values of the accepted point, refilled per point.
    real_snapshot: &'a mut Vec<(crate::NodeId, Value)>,
    /// Node id to index in `TransientResult::digital_traces`.
    digital_trace_indices: &'a mut rustc_hash::FxHashMap<crate::NodeId, usize>,
    /// Node id to index in `TransientResult::real_traces`.
    real_trace_indices: &'a mut rustc_hash::FxHashMap<crate::NodeId, usize>,
    /// Which nodes output projection retains an event trace for.
    retained_event_nodes: &'a [bool],
    /// The run's bus declarations resolved onto node ids, lent to the sample
    /// hook. Run-constant: resolved once, published at every accepted point.
    sample_buses: &'a [TransientDigitalBus],
    /// The HDL variables `.ESAVE` named, recorded beside the nets.
    hdl_variables: &'a mut hdl_variables::HdlVariableCapture,
}

/// Project a committed digital snapshot onto the codes the sample hook carries.
///
/// The abort layer is a leaf and cannot name `DigitalValue`, so the hook takes
/// the event code instead — the encoding the result document, the GUI worker
/// contract and the evidence type downstream already agree on. The projection
/// is a second run-lifetime buffer rather than a temporary because the hook's
/// contract is that reporting a point costs no allocation: `clear` keeps the
/// capacity the run has already grown, so only the first accepted point
/// allocates.
///
/// It is derived from the snapshot rather than filled from the circuit a second
/// time so that the two views cannot disagree about which point they describe.
fn fill_digital_event_codes(
    snapshot: &[(crate::NodeId, crate::xspice::DigitalValue)],
    codes: &mut Vec<(crate::NodeId, DigitalEventCode)>,
) {
    codes.clear();
    codes.extend(
        snapshot
            .iter()
            .map(|&(node_id, value)| (node_id, DigitalEventCode(value.event_code()))),
    );
}

/// Bring one net's entry of a published event snapshot, ascending by net, up
/// to date: its value now, or no entry where it has none to publish.
fn publish_event_net<T>(
    snapshot: &mut Vec<(crate::NodeId, T)>,
    node: crate::NodeId,
    value: Option<T>,
) {
    match (
        snapshot.binary_search_by_key(&node, |&(other, _)| other),
        value,
    ) {
        (Ok(at), Some(value)) => snapshot[at].1 = value,
        (Ok(at), None) => drop(snapshot.remove(at)),
        (Err(at), Some(value)) => snapshot.insert(at, (node, value)),
        (Err(_), None) => {}
    }
}

/// Whether a real event net's value is a number, rather than the state of a
/// four-state net nothing drives or several disagree on, which has a trace of
/// its own and no place among the published numbers.
fn is_numeric_event_value(value: Value) -> bool {
    rspice_veriloga_runtime::real_net::RealSlot::from_abi(value)
        .state()
        .is_none()
}

/// Where the scheduled-checkpoint cursor currently stands.
struct ScheduledCheckpointPoint<'a> {
    scheduled_times: &'a [Value],
    cursor: &'a mut usize,
    checkpoint_netlist: &'a Netlist,
    accepted_time: Value,
    /// A model has finished the run: a point accepted after its `$finish`,
    /// `$stop` or `$fatal` has nothing left to resume, so it takes no
    /// checkpoint.
    design_finished: bool,
}

/// The identity a scheduled checkpoint is stamped with.
#[derive(Clone, Copy)]
struct ScheduledCheckpointIdentity<'a> {
    fingerprint: u64,
    netlist_identity: &'a str,
    restart_identity: &'a Option<String>,
    simulation_identity: &'a str,
}

/// The accepted point it captures.
#[derive(Clone, Copy)]
struct ScheduledCheckpointState<'a> {
    fft_history: Option<&'a TransientFftHistory>,
    solution: &'a [Value],
    /// The last row the run published, from another solution than
    /// `solution`, which a checkpoint taken here carries.
    published: Option<checkpoint::PublishedSource<'a>>,
    circuit: &'a crate::circuit::CircuitData,
    matrix: &'a crate::solver::StaticMatrix,
    startup_mode: TransientStartupMode,
}

/// The integrator state that goes with it.
#[derive(Clone, Copy)]
struct ScheduledCheckpointIntegration<'a> {
    integration_max_step: Value,
    integration_continuation: Option<ProposedIntegrationContinuation>,
    integration_stop_time: Value,
    pending_tline_arrivals: &'a [Value],
    /// Asked for its edge completions only when a checkpoint is due.
    breakpoints: &'a BreakpointManager,
    /// The run of floor landings in progress, which a resumed run continues.
    floor_grid: FloorLandingGrid,
    event_restart: Option<EventRestart>,
}

/// The device histories it must carry.
struct ScheduledCheckpointHistories<'a> {
    bsim3_history: &'a Bsim3TransientHistory,
    bsim4_history: &'a Bsim4TransientHistory,
    mosfet_history: &'a MosfetTransientHistory,
    jfet_history: &'a JfetTransientHistory,
    bjt_history: &'a BjtTransientHistory,
    diode_history: &'a DiodeTransientHistory,
    vbic_snapshot_cache: &'a [Option<BjtChargeSnapshot>],
    accepted_integration_runtime_capture: AcceptedIntegrationRuntimeCapture<'a>,
}

/// Snapshot delivery and retained-memory accounting at an accepted boundary.
struct ScheduledCheckpointSink<'a> {
    retained_result_values: usize,
    retained_scheduled_checkpoint_values: &'a mut usize,
    retained_scheduled_transport_bytes: &'a mut usize,
    captured: &'a mut Vec<ScheduledTransientCheckpoint>,
    observer: Option<&'a TransientCheckpointObserver<'a>>,
}

/// The interval one resolved transient run covers.
#[derive(Clone, Copy)]
struct TransientRunWindow<'a> {
    tstop: Value,
    max_step: Value,
    startup_mode: TransientStartupMode,
    dc_seed: Option<&'a super::PeriodicDcOperatingPointSeed>,
    integral_trace: Option<&'a std::cell::RefCell<TransientIntegralTrace>>,
}

/// How a resumed run picks up: the checkpoint to resume from, how strictly it
/// is validated, what to do with the final checkpoint, and the times further
/// checkpoints are scheduled at.
#[derive(Clone, Copy)]
struct TransientResumePlan<'a> {
    resume: Option<&'a TransientCheckpoint>,
    resume_validation: ResumeValidation,
    final_checkpoint_retention: FinalCheckpointRetention,
    scheduled_checkpoint_times: &'a [Value],
    checkpoint_observer: Option<&'a TransientCheckpointObserver<'a>>,
    /// Accepted states to capture live: each requested time is a hard
    /// breakpoint, and the run stops once the last one is captured.
    state_capture: Option<&'a state_capture::TransientStateCapture<'a>>,
    /// The caller's sink for the run's rows. `None` keeps them in memory and
    /// returns them as the result's time and waveform columns.
    result_sink: Option<&'a std::cell::RefCell<dyn crate::result_sink::ResultSink + 'a>>,
}

/// Circuit construction and resume validation finish before the integration
/// frame is entered. In particular, model compilation must not share that
/// frame's stack reservation with the circuit builder and semantic analyzer.
struct PreparedTransientCircuit {
    circuit: crate::circuit::CircuitData,
    modified_trapezoidal_coefficients: CompanionCoefficients,
    resume_continuation: Option<ProposedIntegrationContinuation>,
}

/// Identity construction can parse expanded behavioral expressions. Finish it
/// after admission and before reserving the integration body's large frame.
struct AdmittedTransientCircuit {
    prepared: PreparedTransientCircuit,
    identity: CheckpointIdentity,
}

struct TransientCapturePlan {
    voltages: Vec<bool>,
    branch_currents: Vec<bool>,
    event_nodes: Vec<bool>,
}

/// What an `.ESAVE` card asks of the HDL designs, beside the event nets.
/// Only a build with Verilog reads the request.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
enum HdlSave<'a> {
    /// Every signal of every HDL instance's design, down to `depth` levels.
    All { depth: Option<u32> },
    /// The signals of each HDL instance the deck connects to none of its
    /// nets: a testbench, recorded without a card.
    Testbenches,
    /// One name: a signal (a child's port, a bit of a vector), or an
    /// instance or scope, whose signals down to `depth` levels it records.
    Name { name: &'a str, depth: Option<u32> },
    /// Every signal whose traced name a pattern matches.
    Pattern {
        pattern: &'a str,
        depth: Option<u32>,
    },
}

/// The node namespace a run compiles its capture plan against.
///
/// The two halves travel together because retention has to answer both
/// questions at once: whether the deck selected this name, and whether the
/// name has a voltage to select at all. An event-only net answers no to the
/// second whatever the deck said, and the kind it carries is what the refusal
/// names as its carrier.
#[derive(Clone, Copy)]
struct TransientNodeNamespace<'a> {
    /// MNA-ordered node names; `names[i]` is node `i + 1`.
    names: &'a [String],
    /// Aligned with `names`: the event domain that owns each of them outright,
    /// and `None` for a name the analog system resolves.
    event_only: &'a [Option<EventOnlyNetKind>],
    /// Node ids of the private event endpoints converted boundary bits were
    /// moved to (`X1.A__EVENT_0`): the deck net records the same bit under
    /// the author's name, so these are kept only when `esave` lists them.
    converter_endpoints: &'a std::collections::BTreeSet<usize>,
}

/// Resolve a run's bus declarations onto the node ids the sample hook keys by.
///
/// The hook is a layer-0 leaf and publishes ids, while a declaration names
/// nodes, so the table is resolved once per run and lent at every accepted
/// point. A declaration naming a node this run does not have is refused rather
/// than dropped: it would publish a bus the hook cannot key, and the producer
/// that wrote it is inside this crate.
fn transient_sample_buses(
    buses: &[DigitalBusDeclaration],
    node_names: &[String],
) -> Result<Vec<TransientDigitalBus>, String> {
    if buses.is_empty() {
        return Ok(Vec::new());
    }
    let index_of = canonical_node_index(node_names);
    let mut resolved = Vec::with_capacity(buses.len());
    for bus in buses {
        let mut members = Vec::with_capacity(bus.members.len());
        for member in &bus.members {
            let Some(&index) = index_of.get(&canonical_event_name(member)) else {
                return Err(format!(
                    "digital bus '{}' names member '{member}', which is not a node of this circuit",
                    bus.name
                ));
            };
            members.push(index + 1);
        }
        resolved.push(TransientDigitalBus {
            name: bus.name.clone(),
            msb: bus.msb,
            lsb: bus.lsb,
            members,
        });
    }
    Ok(resolved)
}

/// The buses this circuit's mixed Verilog-AMS boundaries declare.
///
/// The builder recorded which deck nodes one vector discrete port's bits landed
/// on and the range the module declared; this names those nodes and turns each
/// into a checked [`DigitalBusDeclaration`]. `Engine` is the source because the
/// engine is what knows it: the declaration comes from a compiled module's own
/// port, not from a schematic's drawing or a document being read back.
///
/// A node id the run's name table does not cover is a build that produced a
/// boundary net outside its own circuit, which is a bug rather than a deck
/// error — it is refused here rather than published as a bus with a hole.
#[cfg(feature = "veriloga")]
fn mixed_module_bus_declarations(
    circuit: &crate::circuit::CircuitData,
    node_names: &[String],
) -> Result<Vec<DigitalBusDeclaration>, SimulationError> {
    let mut declarations = Vec::new();
    for bus in circuit.mixed_signal_boundary_buses() {
        let mut members = Vec::with_capacity(bus.members.len());
        for &node in &bus.members {
            let name = node
                .checked_sub(1)
                .and_then(|index| node_names.get(index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "mixed boundary bus '{}' names circuit node {node}, which this run has no \
                         name for",
                        bus.name
                    ))
                })?;
            members.push(name.clone());
        }
        let (name, msb, lsb) =
            vector_net_bits(&members).unwrap_or_else(|| (bus.name.clone(), bus.msb, bus.lsb));
        declarations.push(
            DigitalBusDeclaration::new(name, msb, lsb, members, super::DigitalBusSource::Engine)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "mixed boundary bus '{}' is not a well-formed declaration: {error}",
                        bus.name
                    ))
                })?,
        );
    }
    Ok(declarations)
}

/// The vector net whose bits a bus's members are, when the deck names them
/// as one: `MODE#1 MODE#0`, the deck spelling of bits 1 and 0 of the net
/// `MODE` (the one a drawn bus gets from the design's netlister), is the net
/// `MODE` from 1 to 0. A bus is a net, so it is labelled by that net rather
/// than by the instance and port that declared it. Members that are not the
/// consecutive bits of one net keep the port's own name and range.
#[cfg(feature = "veriloga")]
fn vector_net_bits(members: &[String]) -> Option<(String, i64, i64)> {
    let mut base = None;
    let mut indices = Vec::with_capacity(members.len());
    for member in members {
        let (stem, index) = member.rsplit_once('#')?;
        if stem.is_empty() || index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if *base.get_or_insert(stem) != stem {
            return None;
        }
        indices.push(index.parse::<i64>().ok()?);
    }
    let (&first, &last) = (indices.first()?, indices.last()?);
    let step = if last >= first { 1 } else { -1 };
    let consecutive = indices.windows(2).all(|pair| pair[1] - pair[0] == step);
    if indices.len() < 2 || !consecutive {
        return None;
    }
    Some((base?.to_owned(), first, last))
}

/// The same answer for a build with no Verilog-A route compiled in.
///
/// A mixed module's vector discrete port is the only boundary in the engine
/// that declares a bus, and without the `veriloga` feature there is no such
/// module to instantiate — so the honest answer is an empty table rather than
/// a second retention rule and a second `TransientResult` shape.
#[cfg(not(feature = "veriloga"))]
fn mixed_module_bus_declarations(
    _circuit: &crate::circuit::CircuitData,
    _node_names: &[String],
) -> Result<Vec<DigitalBusDeclaration>, SimulationError> {
    Ok(Vec::new())
}

/// The words this circuit's code models drive or read: one per digital
/// vector port of two or more bits, named `<instance>.<word>` as the model
/// names the word. A conductor reads in one word only, so a port with a bit
/// an earlier bus already holds is left undeclared: an ADC's word wired
/// straight into a DAC is declared once, by whichever the deck lists first,
/// and a gate's inputs on a converter's bits leave the converter's word whole.
fn code_model_bus_declarations(
    circuit: &crate::circuit::CircuitData,
    node_names: &[String],
    declared: &[DigitalBusDeclaration],
) -> Vec<DigitalBusDeclaration> {
    use crate::xspice::PortConnection;
    let mut claimed: HashSet<String> = declared
        .iter()
        .flat_map(|bus| {
            bus.members
                .iter()
                .map(|member| canonical_event_name(member))
        })
        .collect();
    let mut names: HashSet<String> = declared
        .iter()
        .map(|bus| canonical_event_name(&bus.name))
        .collect();
    let mut words = Vec::new();
    for instance in &circuit.xspice_instances {
        for (port, connection) in instance.ports().iter().zip(instance.connections()) {
            let nodes: Vec<usize> = match connection {
                PortConnection::DigitalVector(nodes) => nodes.clone(),
                PortConnection::DigitalVectorMapped(nodes) => {
                    nodes.iter().map(|bit| bit.node).collect()
                }
                _ => continue,
            };
            if nodes.len() < 2 {
                continue;
            }
            let Some(word) = instance.digital_word(&port.name) else {
                continue;
            };
            let Some(mut members) = nodes
                .iter()
                .map(|&node| {
                    node.checked_sub(1)
                        .and_then(|index| node_names.get(index))
                        .cloned()
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let top = members.len() as i64 - 1;
            let (msb, lsb) = if word.msb_first {
                (0, top)
            } else {
                members.reverse();
                (top, 0)
            };
            // A port with one node on two of its bits is no word.
            if let Ok(bus) = DigitalBusDeclaration::new(
                format!("{}.{}", instance.name, word.label),
                msb,
                lsb,
                members,
                super::DigitalBusSource::Engine,
            ) {
                words.push(bus.with_coding(word.coding));
            }
        }
    }
    // A word that states its coding, a converter's, is a number before it is
    // a set of wires, so it takes its bits before a word that does not.
    words.sort_by_key(|bus| bus.coding.is_unstated());
    let mut buses = Vec::new();
    for bus in words {
        let keys: Vec<String> = bus
            .members
            .iter()
            .map(|member| canonical_event_name(member))
            .collect();
        if names.contains(&canonical_event_name(&bus.name))
            || keys.iter().any(|key| claimed.contains(key))
        {
            continue;
        }
        names.insert(canonical_event_name(&bus.name));
        claimed.extend(keys);
        buses.push(bus);
    }
    buses
}

/// Node name to zero-based node index, under the event-name spelling.
fn canonical_node_index(node_names: &[String]) -> HashMap<String, usize> {
    node_names
        .iter()
        .enumerate()
        .map(|(index, name)| (canonical_event_name(name), index))
        .collect()
}

/// Wall-clock timer used exclusively for transient diagnostics.
///
/// A production run must not pay for operating-system clock queries at every
/// Newton phase when debug timing is disabled. Keeping the optionality inside
/// this tiny wrapper makes the hot-loop call sites explicit while compiling
/// down to a predictable branch and zero clock reads in the disabled case.
#[derive(Debug)]
struct DiagnosticTimer(Option<crate::time_compat::Instant>);

impl DiagnosticTimer {
    #[inline]
    fn start(enabled: bool) -> Self {
        Self(enabled.then(crate::time_compat::Instant::now))
    }

    #[inline]
    fn elapsed(&self) -> std::time::Duration {
        self.0
            .as_ref()
            .map(crate::time_compat::Instant::elapsed)
            .unwrap_or_default()
    }
}

impl TransientCapturePlan {
    #[inline]
    fn canonical_symbol(name: &str) -> String {
        name.trim()
            .chars()
            .map(|character| {
                if character == ':' {
                    '.'
                } else {
                    character.to_ascii_uppercase()
                }
            })
            .collect()
    }

    fn request_selects_node(
        bodies: &InstanceBodies<'_>,
        request: &crate::netlist::OutputRequest,
        candidate: &str,
        project_complete_wildcard: bool,
    ) -> bool {
        let save_owns_direct_patterns = request.directive == OutputDirectiveKind::Save;
        let selected = if save_owns_direct_patterns {
            request.selects_transient_node_voltage_outside_direct_save_voltage(candidate)
        } else if project_complete_wildcard {
            request.selects_transient_node_voltage_except_complete_wildcard(candidate)
        } else {
            request.selects_transient_node_voltage(candidate)
        };
        if selected {
            return true;
        }

        let candidate = Self::canonical_symbol(candidate);
        request.dependencies.iter().any(|dependency| {
            dependency.kind == OutputSymbolKind::Node
                && (!save_owns_direct_patterns
                    || dependency.expression
                    || !dependency.operator.eq_ignore_ascii_case("V"))
                && (!project_complete_wildcard || dependency.symbol.trim() != "*")
                && request
                    .analysis
                    .is_none_or(|analysis| analysis == OutputAnalysisKind::Tran)
                && Engine::resolve_hierarchical_node_name_in(bodies, &dependency.symbol)
                    .is_some_and(|resolved| Self::canonical_symbol(&resolved) == candidate)
        })
    }

    fn request_selects_core_winding_branch(
        request: &crate::netlist::OutputRequest,
        candidate: &str,
    ) -> bool {
        let candidate = Self::canonical_symbol(candidate);
        request.dependencies.iter().any(|dependency| {
            if dependency.kind != OutputSymbolKind::Node
                || !dependency.operator.eq_ignore_ascii_case("N")
                || !request
                    .analysis
                    .is_none_or(|analysis| analysis == OutputAnalysisKind::Tran)
            {
                return false;
            }
            let symbol = Self::canonical_symbol(&dependency.symbol);
            let Some(core_parameter) = symbol.strip_prefix("YMIN!") else {
                return false;
            };
            let Some(winding) = core_parameter.strip_suffix("_BRANCH") else {
                return false;
            };
            winding
                .rsplit_once('_')
                .map(|(_, winding)| winding == candidate)
                .unwrap_or(false)
        })
    }

    fn compile(
        netlist: &Netlist,
        nodes: TransientNodeNamespace<'_>,
        branch_names: &[String],
        // The voltage sources whose currents a Xyce deck that prints a
        // device's current keeps, as Xyce does: every one.
        xyce_voltage_sources: Option<&[String]>,
        external_wildcard_nodes: Option<&HashSet<String>>,
        digital_buses: &[DigitalBusDeclaration],
        esave_nets: Option<&HashSet<String>>,
    ) -> Self {
        let TransientNodeNamespace {
            names: node_names,
            event_only: event_only_nodes,
            converter_endpoints,
        } = nodes;
        // Measurement evaluation currently happens after integration. Until
        // measurements become online reducers, retain all analog operands for
        // measurement decks so output projection cannot change their result.
        // An assertion reads its operands after integration the same way.
        let retain_all = netlist.saves.keeps_everything()
            || !netlist.measurements.is_empty()
            || !netlist.assertions.is_empty()
            || !netlist.vector_files.is_empty()
            || netlist.options.output_snapshots.unwrap_or(false);
        // P()/W() are terminal quantities, not merely branch-current aliases:
        // the power is summed after integration from each requested device's
        // terminal voltages. Those nodes are resolved against the flattened
        // deck as the sum resolves them and looked up by the same spelling,
        // so a hierarchical device's ports are the nodes the sum reads. A
        // deck that cannot be flattened, which the run refuses when it
        // resolves the power, retains every voltage.
        let power_reads = lead_power::LeadPowerReads::of(netlist);
        let retains_power_voltage = |name: &str| match &power_reads {
            Ok(reads) => reads
                .as_ref()
                .is_some_and(|reads| reads.reads_voltage(name)),
            Err(_) => true,
        };
        let mut explicit_saves = netlist.saves.clone();
        let save_owns_complete_wildcard = netlist
            .output_requests
            .iter()
            .any(crate::netlist::OutputRequest::has_complete_transient_save_voltage_wildcard);
        let project_xyce_complete_print_wildcard = netlist.params.expression_dialect()
            == crate::config::ExpressionDialect::Xyce
            && netlist
                .output_requests
                .iter()
                .any(crate::netlist::OutputRequest::has_complete_transient_voltage_wildcard);
        if external_wildcard_nodes.is_some() {
            explicit_saves
                .signals
                .retain(|signal| !matches!(signal, SaveSignal::Voltage(node) if node == "*"));
        }
        // The parser aggregates PRINT and SAVE operands into `netlist.saves`.
        // Reapply a direct SAVE V(*) separately so it keeps SaveSet's
        // one-level matching semantics while also intersecting the
        // parser-certified public node namespace. Builder-private nodes may
        // have no hierarchy separator (for example a DAE state variable), so
        // name-shape filtering alone is not an output-visibility boundary.
        let complete_save_wildcard = save_owns_complete_wildcard.then(|| SaveSet {
            signals: vec![SaveSignal::Voltage("*".to_string())],
            ..SaveSet::default()
        });
        // A `.SAVEBIAS` card writes every node's voltage at the point it
        // picks, which the run reads back from its rows once it has finished.
        let retains_bias_voltages = !netlist.bias_files.saves.is_empty();
        let bodies = InstanceBodies::new(netlist);
        let voltages = node_names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                // An event-only net has no voltage to retain, whatever the
                // deck selected. Its name stays in the namespace so the
                // event traces keep being named through it and every
                // consumer keeps its MNA alignment; the empty column is what
                // "no channel" already means at every reader.
                if event_only_nodes.get(index).is_some_and(Option::is_some) {
                    return false;
                }
                let externally_visible = external_wildcard_nodes
                    .is_some_and(|nodes| nodes.contains(&Self::canonical_symbol(name)));
                retain_all
                    || retains_bias_voltages
                    || retains_power_voltage(name)
                    || (project_xyce_complete_print_wildcard && externally_visible)
                    || complete_save_wildcard.as_ref().is_some_and(|saves| {
                        externally_visible && saves.retains_voltage_operand(name)
                    })
                    || (!explicit_saves.signals.is_empty()
                        && explicit_saves.retains_voltage_operand(name))
                    || netlist.output_requests.iter().any(|request| {
                        let project_complete_wildcard = project_xyce_complete_print_wildcard
                            && request.has_complete_transient_voltage_wildcard();
                        Self::request_selects_node(
                            &bodies,
                            request,
                            name,
                            project_complete_wildcard,
                        )
                    })
                    // A Verilog-A instance's named branch current is one of
                    // its unknowns, solved where a node's voltage is:
                    // `I(X1:br)` keeps it.
                    || (name.contains(':')
                        && (netlist.saves.selects(&format!("I({name})"))
                            || netlist.output_requests.iter().any(|request| {
                                request.selects_transient_device_current(name)
                            })))
            })
            .collect();
        let branch_currents = branch_names
            .iter()
            .map(|name| {
                if crate::xspice::is_auto_bridge_name(name) {
                    // An inserted converter's output branch is plumbing the
                    // deck never named: a blanket selection or a pattern
                    // leaves it out and a `.save` naming it keeps it.
                    return !netlist.saves.keeps_everything()
                        && netlist.saves.selects(&format!("I({name})"))
                        && netlist.saves.signals.iter().any(|signal| {
                            matches!(signal, SaveSignal::Current(saved)
                                if crate::xspice::is_auto_bridge_name(saved))
                        });
                }
                let is_xyce_voltage_source = xyce_voltage_sources.is_some_and(|sources| {
                    sources.iter().any(|source| {
                        Self::canonical_symbol(source) == Self::canonical_symbol(name)
                    })
                });
                retain_all
                    || is_xyce_voltage_source
                    || netlist.saves.selects(&format!("I({name})"))
                    // A device's power reads its lead current.
                    || netlist.saves.selects_power(name)
                    || netlist.output_requests.iter().any(|request| {
                        request.selects_transient_device_current(name)
                            || Self::request_selects_core_winding_branch(request, name)
                    })
            })
            .collect();
        // XSPICE event vectors occupy a distinct result namespace, and `.save`
        // selects analog outputs only: every event net is kept unless
        // ngspice's `esave` limits them (`evtprint.c` `EVTsave`, ruling D-I).
        // `esave none` records no trace at all, so only a list narrows here;
        // a listed bus keeps its members. Without a list, a converter's
        // private endpoint is left out: its bit is the deck net's own trace.
        let listed = esave_nets;
        let mut event_nodes: Vec<bool> = node_names
            .iter()
            .enumerate()
            .map(|(index, name)| match &listed {
                Some(listed) => listed.contains(&canonical_event_name(name)),
                None => !converter_endpoints.contains(&(index + 1)),
            })
            .collect();
        Self::retain_declared_buses(&mut event_nodes, node_names, digital_buses, |bus| {
            listed.as_ref().is_some_and(|listed| listed.contains(bus))
        });
        Self {
            voltages,
            branch_currents,
            event_nodes,
        }
    }

    /// Widen event retention so a selected bus is retained whole.
    ///
    /// A bus is a declaration over member nodes and the only way to read one
    /// is to reassemble the members, so retaining some of them and not others
    /// publishes a declaration no consumer can answer. Selecting any single
    /// member therefore retains every member of that bus.
    ///
    /// `bus_selected` answers the other half. A deck whose bus members are
    /// `DATA#3`..`DATA#0` has no node called `DATA`, so `.SAVE DATA` selects
    /// nothing at all by name; only the declaration says what it meant, and
    /// the whole point of carrying one is that a consumer may name the bus.
    /// What an `esave` card records, checked against the run: the HDL
    /// signals to trace, each once under the name it is traced by, and the
    /// canonical event names a list narrows the event nets to (`None` keeps
    /// every one). A name that is neither an event net, a declared bus of
    /// them, nor a signal, instance or scope of an HDL instance's design is
    /// refused, as ngspice's `esave` refuses a name that is no event node
    /// ("Node %s is not an event node"): recording nothing for a misspelled
    /// net would be a silent omission. So is a pattern that matches none.
    ///
    /// An event net is every net the run records a digital trace for: the
    /// event-only nets, and the deck nets a mixed module's converted boundary
    /// bits are drawn on (`boundary_trace_nodes`), which keep their voltage
    /// as well. Both are recorded by default, so both have to be nameable
    /// here; refusing the second would leave a net the run records that no
    /// selection can keep. A name that is a net is the net, whatever an HDL
    /// instance also declares.
    fn validate_esave_list<V>(
        netlist: &Netlist,
        nodes: TransientNodeNamespace<'_>,
        boundary_trace_nodes: &std::collections::BTreeSet<usize>,
        buses: &[DigitalBusDeclaration],
        mut hdl: impl FnMut(HdlSave<'_>) -> Result<Option<Vec<(String, V)>>, String>,
    ) -> Result<(Vec<V>, Option<HashSet<String>>), SimulationError> {
        let mut traced = HashSet::new();
        let mut variables = Vec::new();
        let mut keep = |signals: Vec<(String, V)>| {
            for (name, variable) in signals {
                if traced.insert(name) {
                    variables.push(variable);
                }
            }
        };
        let (names, depth) = match &netlist.options.xspice_event_trace_save {
            Option::None => {
                keep(
                    hdl(HdlSave::Testbenches)
                        .map_err(SimulationError::Circuit)?
                        .unwrap_or_default(),
                );
                return Ok((variables, None));
            }
            Some(crate::netlist::EventSaveSelection::None) => return Ok((variables, None)),
            Some(crate::netlist::EventSaveSelection::All { depth }) => {
                keep(
                    hdl(HdlSave::All { depth: *depth })
                        .map_err(SimulationError::Circuit)?
                        .unwrap_or_default(),
                );
                return Ok((variables, None));
            }
            Some(crate::netlist::EventSaveSelection::Nets { names, depth }) => (names, *depth),
        };
        let known: HashSet<String> = nodes
            .names
            .iter()
            .zip(nodes.event_only)
            .enumerate()
            .filter(|(index, (_, kind))| {
                kind.is_some() || boundary_trace_nodes.contains(&(index + 1))
            })
            .map(|(_, (name, _))| canonical_event_name(name))
            .collect();
        // A pattern reaches the nets recorded without a card: a converter's
        // private endpoint carries its deck net's bit, and only its own name
        // records it.
        let endpoints: HashSet<String> = nodes
            .converter_endpoints
            .iter()
            .filter_map(|node| nodes.names.get(node.checked_sub(1)?))
            .map(|name| canonical_event_name(name))
            .collect();
        let mut listed = HashSet::new();
        let mut named = HashSet::new();
        for net in names {
            let canonical = canonical_event_name(net);
            if net.contains(['*', '?']) {
                let nets: Vec<&String> = known
                    .iter()
                    .filter(|known| !endpoints.contains(*known))
                    .filter(|known| crate::netlist::hierarchy_pattern_matches(&canonical, known))
                    .collect();
                let signals = hdl(HdlSave::Pattern {
                    pattern: net,
                    depth,
                })
                .map_err(SimulationError::Circuit)?
                .unwrap_or_default();
                let words: Vec<_> = buses
                    .iter()
                    .filter(|bus| {
                        crate::netlist::hierarchy_pattern_matches(
                            &canonical,
                            &canonical_event_name(&bus.name),
                        )
                    })
                    .collect();
                if nets.is_empty() && signals.is_empty() && words.is_empty() {
                    return Err(SimulationError::Circuit(format!(
                        "esave: '{net}' matches no event node or HDL signal"
                    )));
                }
                listed.extend(nets.into_iter().cloned());
                listed.extend(words.into_iter().map(|bus| bus.name.clone()));
                keep(signals);
                continue;
            }
            if known.contains(&canonical) {
                listed.insert(canonical);
                continue;
            }
            if !named.insert(net) {
                continue;
            }
            // Let the host resolve the SPICE instance prefix and the exact
            // HDL spelling before matching a case-folded bus. A boundary
            // vector is already traced through its deck conductors.
            if let Some(signals) =
                hdl(HdlSave::Name { name: net, depth }).map_err(SimulationError::Circuit)?
            {
                if let [(name, _)] = signals.as_slice()
                    && buses.iter().any(|bus| bus.name == *name)
                {
                    listed.insert(name.clone());
                } else {
                    keep(signals);
                }
                continue;
            }
            if let Some(bus) = crate::xspice::event_trace::event_named(
                net,
                buses.iter().map(|bus| (bus.name.as_str(), bus)),
            )
            .map_err(SimulationError::Circuit)?
            {
                listed.insert(bus.name.clone());
                continue;
            }
            return Err(SimulationError::Circuit(format!(
                "esave: node '{net}' is not an event node or an HDL variable"
            )));
        }
        Ok((variables, (!listed.is_empty()).then_some(listed)))
    }

    fn retain_declared_buses(
        event_nodes: &mut [bool],
        node_names: &[String],
        buses: &[DigitalBusDeclaration],
        bus_selected: impl Fn(&str) -> bool,
    ) {
        if buses.is_empty() {
            return;
        }
        let index_of = canonical_node_index(node_names);
        for bus in buses {
            let members: Vec<usize> = bus
                .members
                .iter()
                .filter_map(|member| index_of.get(&canonical_event_name(member)).copied())
                .collect();
            let selected = bus_selected(&bus.name)
                || members
                    .iter()
                    .any(|&index| event_nodes.get(index).copied().unwrap_or(false));
            if !selected {
                continue;
            }
            for index in members {
                if let Some(retained) = event_nodes.get_mut(index) {
                    *retained = true;
                }
            }
        }
    }

    /// Whether every member of `bus` is an event node this run records.
    ///
    /// The companion to [`Self::retain_declared_buses`], asked after the plan
    /// is compiled: that widens retention to a whole bus, and this says whether
    /// it was widened or the bus went unselected altogether. A member the
    /// circuit does not have counts as unrecorded, which is the same answer
    /// [`transient_sample_buses`] refuses on.
    fn records_whole_bus(&self, bus: &DigitalBusDeclaration, node_names: &[String]) -> bool {
        let index_of = canonical_node_index(node_names);
        bus.members.iter().all(|member| {
            index_of
                .get(&canonical_event_name(member))
                .and_then(|&index| self.event_nodes.get(index))
                .copied()
                .unwrap_or(false)
        })
    }

    fn analog_values_per_sample(&self) -> usize {
        self.voltages
            .iter()
            .filter(|&&retain| retain)
            .count()
            .saturating_add(
                self.branch_currents
                    .iter()
                    .filter(|&&retain| retain)
                    .count(),
            )
    }
}

/// Source dialect determines what a waveform means. Timestep policy
/// determines which devices may limit a step of the adaptive integrator.
enum DeviceStepLimits {
    Native(crate::circuit::SourceStepLimits),
    Xyce,
    None,
}

impl DeviceStepLimits {
    fn new(engine: &Engine, circuit: &crate::circuit::CircuitData) -> Self {
        // Explicit USEDEVICEMAX selects Xyce VSRC ceilings even under
        // a different controller. A false value disables every source cap.
        let policy = match engine.config.transient_use_device_max_timestep {
            Some(false) => return Self::None,
            Some(true) => TimestepPolicy::Xyce,
            None => engine.config.resolved_transient_numerical_policy().timestep,
        };
        match policy {
            TimestepPolicy::Native => Self::Native(crate::circuit::SourceStepLimits::new(circuit)),
            TimestepPolicy::Xyce => Self::Xyce,
            TimestepPolicy::Ngspice => Self::None,
        }
    }

    #[inline]
    fn limit(&self, circuit: &crate::circuit::CircuitData, time: Value, maximum: Value) -> Value {
        match self {
            Self::Native(limits) => limits.limit(time, maximum),
            Self::Xyce => circuit
                .voltage_sources
                .xyce_max_timestep_at(TimestepPolicy::Xyce, time)
                .map_or(maximum, |device| maximum.min(device)),
            Self::None => maximum,
        }
    }
}

impl Engine {
    pub(super) fn uses_xyce_damped_transient_solver(
        config: &super::SimulationConfig,
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        config.resolved_transient_numerical_policy().nonlinear == NonlinearPolicy::Xyce
            && !config.transient_nonlinear_nox.unwrap_or(false)
            // Shared LEVEL=2 magnetic residuals require coupled correction
            // equations. A tiny LEVEL=1 vacuum coefficient likewise needs
            // correction-form Newton for its ill-conditioned Schur system.
            && !circuit.has_xyce_core_shared_level2()
            && !circuit.has_xyce_core_shared_level1_ill_conditioned()
    }

    /// Whether a grid point is far enough above the run's start to be a target
    /// of its own.
    ///
    /// The scale-relative margin is the one the normalizer already applies
    /// between two grid points: points this close describe the same instant,
    /// and the caller supplied two spellings of it. A resume makes that
    /// reachable without any duplicate in the grid, because the checkpoint is
    /// cut at the literal stop time while a grid is built from an expression —
    /// `1000.0 * 1e-9` is one ulp above `1.0e-6`. An absolute `1e-30` floor
    /// cannot see that: at microsecond magnitudes it is eight orders below one
    /// ulp, so `resume_time + 1e-30 == resume_time` and the neighbour survives
    /// as the resumed run's first target, one ulp away.
    #[inline]
    fn locked_grid_point_is_after(point: Value, resume_time: Value) -> bool {
        let scale = point.abs().max(resume_time.abs()).max(Value::MIN_POSITIVE);
        point - resume_time > 64.0 * Value::EPSILON * scale
    }

    #[cfg(test)]
    fn normalized_locked_time_grid(grid: &[Value], resume_time: Value) -> Vec<Value> {
        let mut points: Vec<Value> = grid
            .iter()
            .copied()
            .filter(|&point| {
                point.is_finite() && Self::locked_grid_point_is_after(point, resume_time)
            })
            .collect();
        points.sort_by(|a, b| a.total_cmp(b));
        points.dedup_by(|a, b| {
            let scale = a.abs().max(b.abs()).max(Value::MIN_POSITIVE);
            (*a - *b).abs() <= 64.0 * Value::EPSILON * scale
        });
        points
    }

    fn normalized_locked_time_schedule(
        grid: &[Value],
        step_sizes: Option<&[Value]>,
        resume_time: Value,
    ) -> (Vec<Value>, Option<Vec<Value>>) {
        let paired_steps = step_sizes.filter(|steps| steps.len() == grid.len());
        let mut points = grid
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, point)| {
                point.is_finite() && Self::locked_grid_point_is_after(*point, resume_time)
            })
            .collect::<Vec<_>>();
        points.sort_by(|(_, left), (_, right)| left.total_cmp(right));

        let mut normalized = Vec::with_capacity(points.len());
        let mut normalized_steps = paired_steps.map(|_| Vec::with_capacity(points.len()));
        for (original_index, point) in points {
            let duplicate = normalized.last().is_some_and(|previous: &Value| {
                let scale = previous.abs().max(point.abs()).max(Value::MIN_POSITIVE);
                (point - *previous).abs() <= 64.0 * Value::EPSILON * scale
            });
            if duplicate {
                continue;
            }
            normalized.push(point);
            if let (Some(source_steps), Some(target_steps)) =
                (paired_steps, normalized_steps.as_mut())
            {
                target_steps.push(source_steps[original_index]);
            }
        }
        (normalized, normalized_steps)
    }

    /// A contraction inside a locked Xyce grid is the observable trace of an
    /// adaptive retry that restarted OneStep at order one. The locked grid
    /// contains only accepted targets, so replay that restart before the next
    /// interior target while leaving source-breakpoint landings untouched.
    #[inline]
    fn locked_grid_requires_xyce_order_restart(
        grid: &[Value],
        cursor: usize,
        target_is_breakpoint: bool,
    ) -> bool {
        if target_is_breakpoint || cursor < 2 || cursor + 1 >= grid.len() {
            return false;
        }
        let previous_step = grid[cursor - 1] - grid[cursor - 2];
        let current_step = grid[cursor] - grid[cursor - 1];
        let valid_steps = previous_step.is_finite()
            && previous_step > 0.0
            && current_step.is_finite()
            && current_step > 0.0;
        if !valid_steps {
            return false;
        }

        // A contraction is the observable trace of the accepted retry that
        // restarts OneStep at order one.  Keep the preceding interval at its
        // native order: Xyce applies the restart to the first step *after*
        // the contraction, not retroactively to the larger step that landed
        // at the contraction point.
        current_step < 0.75 * previous_step
    }

    #[inline]
    fn requires_locked_grid_order_restart(
        policy: TimestepPolicy,
        grid: &[Value],
        cursor: usize,
        target_is_breakpoint: bool,
    ) -> bool {
        policy == TimestepPolicy::Xyce
            && Self::locked_grid_requires_xyce_order_restart(grid, cursor, target_is_breakpoint)
    }

    /// Xyce IC capacitors use an operating-point-only branch unknown. Their
    /// transient lead current is reconstructed by the time integrator from
    /// the capacitor charge history, rather than being solved as an MNA
    /// branch. RSpice keeps that current in the IC branch unknown, so the two
    /// representations cannot be combined with OneStep's order-2 split
    /// (which deliberately separates the static F and dynamic dQ/dt terms).
    /// Retain the order-1 companion for every circuit containing an IC branch
    /// until the solver has a single canonical representation for this state.
    #[inline]
    fn xyce_one_step_requires_order_one_for_ic_branch(
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        circuit
            .capacitors
            .ic_branch_indices
            .iter()
            .any(Option::is_some)
    }

    /// The OneStep split keeps the static DAE history separate from each
    /// device's dynamic charge history.  RSpice's magnetic companions and
    /// hysteretic switches retain additional accepted state that is not yet
    /// represented by that static-history snapshot.  Keep those topologies on
    /// the canonical companion path until their complete DAE history mapping
    /// is available; mixing the two contracts would silently alter the
    /// physical transient equations.
    #[inline]
    fn xyce_one_step_requires_order_one_for_stateful_topology(
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        (!circuit.inductors.names.is_empty() && !circuit.has_only_xyce_core_inductors())
            || !circuit.coupled_inductor_pairs.is_empty()
            || !circuit.multi_winding_transformers.is_empty()
            || !circuit.vswitches.is_empty()
            || !circuit.iswitches.is_empty()
            || !circuit.generic_switches.is_empty()
            || !circuit.veriloga_one_step_dae_split_safe()
    }

    /// Refuse every authored voltage operand that names an event-only net.
    ///
    /// The card said `V(q)` of a net the analog solver does not resolve, and
    /// the only answer the run could give is the placeholder row's zero. That
    /// is the defect, so the request is refused here — with both the circuit
    /// and the deck's output cards in hand, before the run solves anything —
    /// rather than answered wrongly.
    ///
    /// `analysis` is the namespace being built, and it does two jobs: a card
    /// qualified for another analysis is that analysis's business and is
    /// skipped, and the refusal names the card the reader wrote. The rule is
    /// decided on the circuit rather than per analysis, so a transient, an
    /// operating point and a `.DC` sweep all come through here.
    ///
    /// Wildcards are deliberately exempt. `V(*)` and `.SAVE ALL` ask for
    /// whatever the run has; they assert nothing about any one net, so they
    /// skip an event-only net silently, exactly as they skip a node the deck
    /// never mentions. Only a named operand is an assertion. A `.SAVE` is an
    /// assertion only in its typed spelling, for the reason given at the check
    /// itself.
    ///
    /// A bare symbol in a `.MEAS` (`.MEASURE TRAN t FIND q WHEN ...`) is not
    /// an accessor call and so is not among a card's typed dependencies; that
    /// spelling meets the same sentence after the run, from the measurement
    /// resolver, because its signal table has no entry for the net either.
    pub(in crate::engine) fn refuse_authored_event_only_voltages(
        netlist: &Netlist,
        node_names: &[String],
        event_only_nodes: &[Option<EventOnlyNetKind>],
        analysis: OutputAnalysisKind,
    ) -> Result<(), SimulationError> {
        if !event_only_nodes.iter().any(Option::is_some) {
            return Ok(());
        }
        let event_only_name = |symbol: &str| -> Option<(String, EventOnlyNetKind)> {
            if symbol.contains('*') || symbol.contains('?') {
                return None;
            }
            let wanted = TransientCapturePlan::canonical_symbol(symbol);
            node_names
                .iter()
                .zip(event_only_nodes)
                .filter_map(|(name, kind)| kind.map(|kind| (name, kind)))
                .find(|(name, _)| TransientCapturePlan::canonical_symbol(name.as_str()) == wanted)
                .map(|(name, kind)| (name.clone(), kind))
        };
        // A `.SAVE` is a retention selector rather than a request for a
        // number, but only its BARE spelling is kind-agnostic: `.save q` and
        // the CLI's `--save q` become `SaveSignal::Raw`, and a raw name names
        // the event trace, which this net really has. `.save v(q)` is the
        // typed spelling and asks for a voltage the net does not have, so it
        // has to be refused like every other typed operand. (The event trace
        // itself is kept whatever `.save` lists; only `esave` limits it.) The
        // frontend override path synthesizes a `V(q)` dependency from a `Raw`,
        // so the two are told apart by the save set, not by the dependency.
        let typed_save = |name: &str| {
            netlist.saves.signals.iter().any(|signal| match signal {
                SaveSignal::Voltage(saved) => saved.eq_ignore_ascii_case(name),
                SaveSignal::VoltageDiff(pos, neg) => {
                    pos.eq_ignore_ascii_case(name) || neg.eq_ignore_ascii_case(name)
                }
                _ => false,
            })
        };
        for request in &netlist.output_requests {
            // A card qualified for another analysis is that analysis's
            // business, and the other namespaces are not built here.
            if !request
                .analysis
                .is_none_or(|qualifier| qualifier == analysis)
            {
                continue;
            }
            for dependency in &request.dependencies {
                if dependency.kind != crate::netlist::OutputSymbolKind::Node {
                    continue;
                }
                if !matches!(
                    dependency.operator.to_ascii_uppercase().as_str(),
                    "V" | "VR" | "VI" | "VM" | "VP" | "VDB"
                ) {
                    continue;
                }
                let Some((name, kind)) = event_only_name(&dependency.symbol) else {
                    continue;
                };
                if request.directive == crate::netlist::OutputDirectiveKind::Save
                    && !typed_save(&dependency.symbol)
                {
                    continue;
                }
                return Err(SimulationError::Netlist(
                    crate::analysis::measure_signals::event_only_voltage_operand_refusal(
                        request,
                        analysis,
                        format!("{}({})", dependency.operator, dependency.symbol),
                        &name,
                        kind,
                    ),
                ));
            }
        }
        Ok(())
    }

    fn derived_transient_branch_currents(
        netlist: &Netlist,
        circuit: &crate::circuit::CircuitData,
        existing_branch_names: &[String],
    ) -> Vec<DerivedTransientBranchCurrent> {
        // An empty save set means the public engine API retains every vector.
        // Measurements are evaluated after integration and may reference a
        // current absent from .PRINT/.SAVE, so remain conservative for them.
        // Physical impulse owners must remain named even when their finite
        // current columns are not selected. The capture plan still controls
        // per-sample analog storage independently.
        let retain_all = netlist.saves.keeps_everything()
            || !netlist.measurements.is_empty()
            || circuit
                .bjts
                .devices
                .iter()
                .any(|model| model.legacy_excess_phase_delay() > 0.0);
        let requests_derived_current = netlist
            .saves
            .signals
            .iter()
            .any(|signal| matches!(signal, SaveSignal::Current(_)))
            || netlist.saves.requests_power()
            || netlist
                .output_requests
                .iter()
                .any(|request| request.requires_transient_device_current_operand());
        // A meter's label is named whatever the deck saves: `@x1[iout]` is
        // a current because `I(x1:iout)` is a branch of the result, as the
        // meter's own `I(x1:out)` is, whether or not its samples are kept.
        let labels: HashSet<String> = circuit
            .veriloga_terminal_labels()
            .iter()
            .map(|(_, label)| label.to_ascii_lowercase())
            .collect();
        if !retain_all && !requests_derived_current && labels.is_empty() {
            return Vec::new();
        }
        Self::derived_transient_branch_candidates(circuit, existing_branch_names, &mut |name| {
            retain_all
                || labels.contains(&name.to_ascii_lowercase())
                || netlist.saves.selects(&format!("I({name})"))
                || netlist.saves.selects_power(name)
                || netlist
                    .output_requests
                    .iter()
                    .any(|request| request.selects_transient_device_current(name))
        })
    }

    /// The lead currents the circuit solves no branch for but works out from a solution, those
    /// `select` takes by device name: one per name, an MNA branch's name never, and the first
    /// device to take a name keeping it.
    fn derived_transient_branch_candidates(
        circuit: &crate::circuit::CircuitData,
        existing_branch_names: &[String],
        select: &mut dyn FnMut(&str) -> bool,
    ) -> Vec<DerivedTransientBranchCurrent> {
        // Real MNA branches take precedence over synthesized lead currents,
        // and the first derived device with a duplicate name wins.  The old
        // implementation preserved that rule by linearly scanning both the
        // MNA names and every branch already appended for every candidate.
        // Large passive decks therefore spent O(devices^2) time here before
        // the first transient step, only to discard unrequested currents in a
        // second pass.  Track canonical names once and apply output selection
        // before materializing a branch instead.
        let mut seen_names = HashSet::with_capacity(
            existing_branch_names
                .len()
                .saturating_add(circuit.resistors.names.len())
                .saturating_add(circuit.capacitors.names.len())
                .saturating_add(circuit.current_sources.names.len())
                .saturating_add(circuit.vccs.names.len())
                .saturating_add(circuit.cccs.names.len())
                .saturating_add(circuit.diodes.devices.len())
                .saturating_add({
                    #[cfg(feature = "veriloga-builtins-base")]
                    {
                        circuit.generated_veriloga_devices().len()
                    }
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    {
                        0
                    }
                }),
        );
        seen_names.extend(
            existing_branch_names
                .iter()
                .map(|name| name.to_ascii_lowercase()),
        );

        let mut derived = Vec::new();
        let mut consider = |name: &str, branch: DerivedTransientBranchCurrent| {
            if !seen_names.insert(name.to_ascii_lowercase()) {
                return;
            }
            if select(name) {
                derived.push(branch);
            }
        };

        for (index, name) in circuit.resistors.names.iter().enumerate() {
            consider(
                name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::LinearResistor,
                    index,
                },
            );
        }
        for (index, name) in circuit.capacitors.names.iter().enumerate() {
            if circuit.capacitors.is_internal(index) {
                continue;
            }
            consider(
                name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::LinearCapacitor,
                    index,
                },
            );
        }
        for (index, name) in circuit.current_sources.names.iter().enumerate() {
            consider(
                name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::IndependentCurrentSource,
                    index,
                },
            );
        }
        for (index, name) in circuit.vccs.names.iter().enumerate() {
            consider(
                name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::VoltageControlledCurrentSource,
                    index,
                },
            );
        }
        for (index, name) in circuit.cccs.names.iter().enumerate() {
            consider(
                name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource,
                    index,
                },
            );
        }
        // A split RSW sidewall's current is part of its owner's I(D).
        for (index, diode) in circuit
            .diodes
            .devices
            .iter()
            .enumerate()
            .filter(|(_, diode)| diode.split_sidewall_owner().is_none())
        {
            consider(
                &diode.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::NativeDiode,
                    index,
                },
            );
        }
        // A metered instance's current is its meter's, solved rather than
        // stamped; considered first, it wins the instance's name over the
        // generated device's own lead current below.
        for (index, meter) in circuit.veriloga_terminal_meters().iter().enumerate() {
            if !meter.instance_current {
                continue;
            }
            consider(
                &meter.instance,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::VerilogATerminalMeter,
                    index,
                },
            );
        }
        // Each label a meter declares names its branch too, as AC names it:
        // `I(x1:iout)` is the current of the meter `x1:out`.
        for (index, (_, label)) in circuit.veriloga_terminal_labels().iter().enumerate() {
            consider(
                label,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::VerilogATerminalLabel,
                    index,
                },
            );
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for (index, device) in circuit.generated_veriloga_devices().iter().enumerate() {
            if device.external_terminals().len() != 2 {
                continue;
            }
            consider(
                &device.instance_name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::GeneratedVerilogA,
                    index,
                },
            );
        }
        for (index, binding) in circuit.xyce_memristors.iter().enumerate() {
            consider(
                &binding.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::XyceMemristor,
                    index,
                },
            );
        }
        for (index, source) in circuit
            .behavioral_sources
            .current_sources
            .iter()
            .enumerate()
        {
            consider(
                &source.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::BehavioralCurrentSource,
                    index,
                },
            );
        }
        for (index, switch) in circuit.vswitches.iter().enumerate() {
            consider(
                &switch.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::VoltageSwitch,
                    index,
                },
            );
        }
        for (index, switch) in circuit.iswitches.iter().enumerate() {
            consider(
                &switch.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::CurrentSwitch,
                    index,
                },
            );
        }
        for (index, switch) in circuit.generic_switches.iter().enumerate() {
            consider(
                &switch.name,
                DerivedTransientBranchCurrent {
                    kind: DerivedTransientBranchCurrentKind::GenericSwitch,
                    index,
                },
            );
        }
        derived
    }

    #[inline]
    fn derived_transient_branch_name_ref(
        circuit: &crate::circuit::CircuitData,
        branch: DerivedTransientBranchCurrent,
    ) -> &str {
        match branch.kind {
            DerivedTransientBranchCurrentKind::LinearResistor => {
                &circuit.resistors.names[branch.index]
            }
            DerivedTransientBranchCurrentKind::LinearCapacitor => {
                &circuit.capacitors.names[branch.index]
            }
            DerivedTransientBranchCurrentKind::IndependentCurrentSource => {
                &circuit.current_sources.names[branch.index]
            }
            DerivedTransientBranchCurrentKind::VoltageControlledCurrentSource => {
                &circuit.vccs.names[branch.index]
            }
            DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource => {
                &circuit.cccs.names[branch.index]
            }
            DerivedTransientBranchCurrentKind::NativeDiode => {
                &circuit.diodes.devices[branch.index].name
            }
            DerivedTransientBranchCurrentKind::VerilogATerminalMeter => {
                &circuit.veriloga_terminal_meters()[branch.index].instance
            }
            DerivedTransientBranchCurrentKind::VerilogATerminalLabel => {
                &circuit.veriloga_terminal_labels()[branch.index].1
            }
            #[cfg(feature = "veriloga-builtins-base")]
            DerivedTransientBranchCurrentKind::GeneratedVerilogA => circuit
                .generated_veriloga_devices()
                .two_terminal_instance_name(branch.index)
                .expect("derived generated-device branch index is topology-aligned"),
            DerivedTransientBranchCurrentKind::XyceMemristor => {
                &circuit.xyce_memristors[branch.index].name
            }
            DerivedTransientBranchCurrentKind::BehavioralCurrentSource => {
                &circuit.behavioral_sources.current_sources[branch.index].name
            }
            DerivedTransientBranchCurrentKind::VoltageSwitch => {
                &circuit.vswitches[branch.index].name
            }
            DerivedTransientBranchCurrentKind::CurrentSwitch => {
                &circuit.iswitches[branch.index].name
            }
            DerivedTransientBranchCurrentKind::GenericSwitch => {
                &circuit.generic_switches[branch.index].name
            }
        }
    }

    fn derived_transient_branch_name(
        circuit: &crate::circuit::CircuitData,
        branch: DerivedTransientBranchCurrent,
    ) -> String {
        Self::derived_transient_branch_name_ref(circuit, branch).to_owned()
    }

    fn solution_node_voltage(solution: &[Value], node: usize) -> Value {
        if node == 0 {
            0.0
        } else {
            solution.get(node - 1).copied().unwrap_or(0.0)
        }
    }

    fn two_terminal_conductance_current(
        solution: &[Value],
        node_pos: usize,
        node_neg: usize,
        conductance: Value,
    ) -> Value {
        let v_pos = Self::solution_node_voltage(solution, node_pos);
        let v_neg = Self::solution_node_voltage(solution, node_neg);
        (v_pos - v_neg) * conductance
    }

    #[inline]
    fn vccs_output_current(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
        index: usize,
    ) -> Result<Value, SimulationError> {
        let source = &circuit.vccs;
        source
            .current_at_control_voltage(
                index,
                Self::solution_node_voltage(solution, source.ctrl_pos[index]),
                Self::solution_node_voltage(solution, source.ctrl_neg[index]),
            )
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "VCCS '{}' current output failed: {error:?}",
                    source.names[index]
                ))
            })
    }

    fn derived_transient_branch_current(
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        (time, side): (Value, SourceTimeSide),
        diode_history: Option<&DiodeTransientHistory>,
        branch: DerivedTransientBranchCurrent,
    ) -> Result<Value, SimulationError> {
        let current = match branch.kind {
            DerivedTransientBranchCurrentKind::LinearResistor => {
                let stamp = circuit.resistors.stamps[branch.index];
                Self::two_terminal_conductance_current(
                    solution,
                    stamp.pp.row,
                    stamp.nn.row,
                    circuit.resistors.output_conductance(branch.index),
                )
            }
            DerivedTransientBranchCurrentKind::LinearCapacitor => {
                circuit.capacitor_lead_current(branch.index, solution)
            }
            DerivedTransientBranchCurrentKind::IndependentCurrentSource => circuit
                .current_sources
                .value_at_time_on_side(branch.index, time, side),
            DerivedTransientBranchCurrentKind::VoltageControlledCurrentSource => {
                Self::vccs_output_current(circuit, solution, branch.index)?
            }
            DerivedTransientBranchCurrentKind::CurrentControlledCurrentSource => {
                let source = &circuit.cccs;
                let coordinate = circuit.num_nodes() + source.ctrl_branch[branch.index] - 1;
                source
                    .current_at_control_current(branch.index, solution[coordinate])
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "CCCS '{}' current output failed: {error:?}",
                            source.names[branch.index]
                        ))
                    })?
            }
            DerivedTransientBranchCurrentKind::NativeDiode => {
                let junction_current = |index: usize| -> Result<Value, SimulationError> {
                    let diode = &circuit.diodes.devices[index];
                    let voltage = Self::solution_node_voltage(solution, diode.node_anode)
                        - Self::solution_node_voltage(solution, diode.node_cathode);
                    let displacement_current = match diode_history {
                        Some(history) => history.cqd_prev.get(index).copied().ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "accepted diode current history is missing instance '{}'",
                                diode.name
                            ))
                        })?,
                        None => 0.0,
                    };
                    // The load's own evaluation where it was of this bias.
                    let (conducted, _) = diode.candidate_stamped_current_and_conductance(voltage);
                    Ok(conducted + displacement_current)
                };
                // The anode current also feeds a split RSW sidewall.
                junction_current(branch.index)?
                    + match circuit.diodes.split_sidewall_of(branch.index) {
                        Some(sidewall) => junction_current(sidewall)?,
                        None => 0.0,
                    }
            }
            DerivedTransientBranchCurrentKind::VerilogATerminalMeter => circuit
                .veriloga_terminal_meter_current(
                    solution,
                    &circuit.veriloga_terminal_meters()[branch.index],
                )
                .map_err(SimulationError::Circuit)?,
            DerivedTransientBranchCurrentKind::VerilogATerminalLabel => {
                let meter = circuit.veriloga_terminal_labels()[branch.index].0;
                circuit
                    .veriloga_terminal_meter_current(
                        solution,
                        &circuit.veriloga_terminal_meters()[meter],
                    )
                    .map_err(SimulationError::Circuit)?
            }
            #[cfg(feature = "veriloga-builtins-base")]
            DerivedTransientBranchCurrentKind::GeneratedVerilogA => circuit
                .generated_veriloga_devices()
                .primary_terminal_current(branch.index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "generated Verilog-A instance '{}' has no primary terminal current",
                        Self::derived_transient_branch_name_ref(circuit, branch)
                    ))
                })?,
            DerivedTransientBranchCurrentKind::XyceMemristor => {
                let binding = &circuit.xyce_memristors[branch.index];
                let v_pos = Self::solution_node_voltage(solution, binding.node_pos);
                let v_neg = Self::solution_node_voltage(solution, binding.node_neg);
                let x = Self::solution_node_voltage(solution, binding.node_x);
                let resistance_factor = binding
                    .resistance_noise
                    .as_ref()
                    .map_or(1.0, |noise| noise.resistance_factor());
                binding
                    .device
                    .current_output_with_resistance_factor(v_pos, v_neg, x, resistance_factor)
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "{} memristor '{}' output evaluation failed: {error}",
                            binding.device.family_name(),
                            binding.name
                        ))
                    })?
            }
            DerivedTransientBranchCurrentKind::BehavioralCurrentSource => {
                circuit.behavioral_sources.current_sources[branch.index]
                    .evaluate(solution, time)
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?
            }
            DerivedTransientBranchCurrentKind::VoltageSwitch => {
                circuit.vswitches[branch.index].terminal_current(solution)
            }
            DerivedTransientBranchCurrentKind::CurrentSwitch => {
                let switch = &circuit.iswitches[branch.index];
                if let Some(row) = switch.current_row {
                    return Ok(solution[row - 1]);
                }
                Self::two_terminal_conductance_current(
                    solution,
                    switch.node_pos,
                    switch.node_neg,
                    1.0 / switch.resistance().max(1.0e-30),
                )
            }
            DerivedTransientBranchCurrentKind::GenericSwitch => {
                let switch = &circuit.generic_switches[branch.index];
                Self::two_terminal_conductance_current(
                    solution,
                    switch.node_pos,
                    switch.node_neg,
                    switch.conductance(),
                )
            }
        };
        Ok(current)
    }

    fn xyce_memristor_resistance_output(
        binding: &crate::circuit::XyceMemristorBinding,
        solution: &[Value],
    ) -> Result<Option<Value>, SimulationError> {
        let v_pos = Self::solution_node_voltage(solution, binding.node_pos);
        let v_neg = Self::solution_node_voltage(solution, binding.node_neg);
        let x = Self::solution_node_voltage(solution, binding.node_x);
        let resistance_factor = binding
            .resistance_noise
            .as_ref()
            .map_or(1.0, |noise| noise.resistance_factor());
        binding
            .device
            .resistance_output_with_factor(v_pos, v_neg, x, resistance_factor)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "{} memristor '{}' resistance output evaluation failed: {error}",
                    binding.device.family_name(),
                    binding.name
                ))
            })
    }

    fn initial_transient_branch_currents(
        circuit: &mut crate::circuit::CircuitData,
        solution: &[Value],
        num_nodes: usize,
        (time, source_side): (Value, SourceTimeSide),
        uic_requested: bool,
        derived_branches: &[DerivedTransientBranchCurrent],
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let mut currents: Vec<Vec<Value>> = (0..circuit.num_branches())
            .map(|i| {
                let value = solution.get(num_nodes + i).copied().unwrap_or(0.0);
                vec![circuit.transient_lead_current(i, solution, value)]
            })
            .collect();
        for &branch in derived_branches {
            let current = if uic_requested
                && matches!(
                    branch.kind,
                    DerivedTransientBranchCurrentKind::IndependentCurrentSource
                ) {
                // Xyce's NOOP/UIC initialization emits the pre-source-load
                // lead-current state at t=0.  The source value becomes
                // observable on the first accepted transient step; ordinary
                // operating-point startup continues to report its value at
                // the initial sample.
                0.0
            } else {
                Self::derived_transient_branch_current(
                    circuit,
                    solution,
                    (time, source_side),
                    None,
                    branch,
                )?
            };
            currents.push(vec![current]);
        }
        Ok(currents)
    }

    pub(super) fn transient_result_value_count(result: &TransientResult) -> usize {
        crate::transient_observation::current_impulse_value_count(
            result.current_impulses.as_deref(),
        )
        .saturating_add(crate::transient_observation::voltage_impulse_value_count(
            result.voltage_impulses.as_deref(),
        ))
        .saturating_add(Self::transient_waveform_value_count(result))
    }

    fn transient_waveform_value_count(result: &TransientResult) -> usize {
        result
            .time
            .len()
            .saturating_add(
                result
                    .voltages
                    .iter()
                    .map(Vec::len)
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .branch_currents
                    .iter()
                    .map(Vec::len)
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .device_op_traces
                    .iter()
                    .map(|trace| trace.values.len())
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .store_traces
                    .iter()
                    .map(|trace| trace.values.len())
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .digital_traces
                    .iter()
                    .map(|trace| trace.points.len().saturating_mul(2))
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .real_traces
                    .iter()
                    .map(|trace| trace.points.len().saturating_mul(2))
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(
                result
                    .fft_results
                    .iter()
                    .map(|spectrum| {
                        let bin_values = spectrum
                            .bins
                            .len()
                            .saturating_mul(fft::FFT_RETAINED_VALUES_PER_BIN);
                        let metric_values = spectrum.metrics.as_ref().map_or(0, |metrics| {
                            7usize
                                .saturating_add(usize::from(metrics.sfdr_spur_frequency.is_some()))
                                .saturating_add(
                                    metrics
                                        .largest_harmonics
                                        .len()
                                        .saturating_mul(fft::FFT_RETAINED_VALUES_PER_HARMONIC),
                                )
                        });
                        bin_values
                            .saturating_add(metric_values)
                            .saturating_add(if spectrum.status.is_complete() { 0 } else { 2 })
                    })
                    .fold(0usize, usize::saturating_add),
            )
    }

    fn ensure_transient_result_limits(
        &self,
        retained_values: usize,
    ) -> Result<(), SimulationError> {
        self.ensure_result_values(retained_values)
    }

    fn transient_initial_trace_capacity(
        &self,
        duration: Value,
        max_step: Value,
        values_per_sample: usize,
    ) -> usize {
        const MAX_EAGER_TRACE_POINTS: usize = 65_536;
        let requested =
            if duration.is_finite() && duration > 0.0 && max_step.is_finite() && max_step > 0.0 {
                (duration / max_step).ceil() as usize
            } else {
                1
            };
        let with_headroom = requested
            .saturating_add(requested / 8)
            .saturating_add(4)
            .max(1);
        let value_bound = self.config.resource_limits.max_result_values / values_per_sample.max(1);
        with_headroom
            .min(value_bound.max(1))
            .min(MAX_EAGER_TRACE_POINTS)
    }

    fn record_transient_solution_sample(
        &self,
        result: &mut TransientResult,
        rows: &mut TransientRows<'_>,
        circuit: &mut crate::circuit::CircuitData,
        sample: TransientSample<'_>,
        sources: TransientSampleSources<'_>,
        request: TransientCaptureRequest<'_>,
    ) -> Result<usize, SimulationError> {
        let TransientCaptureRequest {
            row_sources,
            current_limits,
            record_device_op_traces,
            saved_device_ops,
            capture,
            integral_trace,
            waves,
        } = request;
        let TransientSampleSources {
            source_side,
            mosfet_history,
            jfet_history,
            bjt_history,
            diode_history,
            charges: _,
        } = sources;
        let TransientSample {
            solution,
            num_nodes,
            time,
            step_size,
        } = sample;
        let integral_count =
            integral_trace.map_or(0, |_| circuit.behavioral_sources.integral_count());
        let next_point_count = rows.points().saturating_add(1);
        // A row written to the caller's sink is the sink's to hold; only what
        // stays in the result counts against the run's result budget.
        let keeps_rows = rows.keeps_rows();
        let held_row_values = if keeps_rows {
            capture.analog_values_per_sample()
        } else {
            0
        };
        // A sink keeps the step size and the store traces in the row.
        let step_slot = rows.layout().step_slot();
        let store_slots = rows.layout().store_slots();
        let held_beside_rows = if step_slot.is_some() {
            0
        } else {
            result.store_traces.len().saturating_add(1)
        };
        self.ensure_result_shape(
            next_point_count,
            held_row_values
                .saturating_add(held_beside_rows)
                .saturating_add(integral_count),
        )?;
        let mut added_values = usize::from(step_slot.is_none());
        if let Some(trace) = integral_trace {
            added_values = added_values.saturating_add(trace.borrow_mut().record(circuit)?);
        }
        if step_slot.is_none() {
            result.step_sizes.push(step_size);
        }
        for (index, binding) in circuit.xyce_memristors.iter_mut().enumerate() {
            let trace = result.store_traces.get_mut(index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "{} memristor '{}' resistance output channel is missing",
                    binding.device.family_name(),
                    binding.name
                ))
            })?;
            if let Some(resistance) = Self::xyce_memristor_resistance_output(binding, solution)? {
                binding.resistance_store = resistance;
            }
            match store_slots {
                Some(first) => rows.gather().1[first + index] = binding.resistance_store,
                None => {
                    trace.values.push(binding.resistance_store);
                    added_values = added_values.saturating_add(1);
                }
            }
        }

        // The saved values are gathered into the run's reused row buffer and
        // written as one row. They are the solved currents plus any explicit
        // passive shunts. A Xyce IC capacitor's branch is now its physical
        // terminal-KCL current, so post-solving reconstruction would only
        // discard precision.
        let (layout, row) = rows.gather();
        row_sources.fill(
            circuit,
            RowPoint {
                solution,
                time,
                source_side,
                step_size,
                diode_history,
            },
            row,
        )?;
        if keeps_rows {
            added_values = added_values
                .saturating_add(layout.voltage_nodes().len())
                .saturating_add(layout.current_branches().len());
        }
        if !current_limits.is_empty() {
            added_values = added_values.saturating_add(current_limits::write(
                current_limits,
                row,
                store_slots,
                &mut result.store_traces,
            ));
        }
        let device_ops = if record_device_op_traces {
            Some((
                SavedDeviceOps::keep(
                    saved_device_ops,
                    circuit
                        .transient_device_op_report(
                            solution,
                            &diode_history.cqd_prev,
                            &bjt_history.accepted_terminal_currents,
                            Some(&bjt_history.accepted_external_bc_current),
                            Some([
                                &jfet_history.accepted_cqgs,
                                &jfet_history.accepted_cqgd,
                                &jfet_history.accepted_cqds,
                            ]),
                            Some(&mosfet_history.accepted_displacement_currents),
                        )
                        .map_err(SimulationError::Circuit)?,
                ),
                Self::veriloga_terminal_meter_observables(circuit, solution)?,
            ))
        } else {
            None
        };
        // A sink keeps the device values in the row; a run in memory, in
        // the result's device traces.
        let device_ops = match device_ops {
            Some((report, observed)) if rows.layout().device_op_slots().is_some() => {
                rows.gather_device_ops(&report, &observed)?;
                None
            }
            other => other,
        };
        rows.push(time)?;
        if let Some((report, observed)) = device_ops {
            added_values = added_values.saturating_add(result.record_device_op_sample(
                rows.points(),
                report,
                &observed,
            ));
        }
        if let Some(waves) = waves {
            waves.borrow_mut().accept(
                (time, source_side),
                circuit,
                solution,
                num_nodes,
                Some(diode_history),
                &|circuit| {
                    circuit.transient_device_op_report(
                        solution,
                        &diode_history.cqd_prev,
                        &bjt_history.accepted_terminal_currents,
                        Some(&bjt_history.accepted_external_bc_current),
                        Some([
                            &jfet_history.accepted_cqgs,
                            &jfet_history.accepted_cqgd,
                            &jfet_history.accepted_cqds,
                        ]),
                        Some(&mosfet_history.accepted_displacement_currents),
                    )
                },
            )?;
        }
        circuit.accept_generic_switch_transient_step();
        Ok(added_values)
    }

    /// The metered Verilog-A terminal currents at `solution`, as the device
    /// observables an `@x1[ia]` probe reads, under each label the meter
    /// carries. Recorded beside every device report, so they exist at every
    /// sample the report does, the first after a checkpoint resume included.
    pub(in crate::engine) fn veriloga_terminal_meter_observables(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
    ) -> Result<Vec<(String, String, Value)>, SimulationError> {
        let mut observables = Vec::new();
        for meter in circuit.veriloga_terminal_meters() {
            let current = circuit
                .veriloga_terminal_meter_current(solution, meter)
                .map_err(SimulationError::Circuit)?;
            observables.extend(
                meter
                    .labels()
                    .map(|label| (meter.instance.clone(), label.to_owned(), current)),
            );
        }
        observables.extend(circuit.veriloga_variable_observables(solution));
        observables.extend(
            circuit
                .veriloga_instance_powers(solution)
                .map_err(SimulationError::Circuit)?
                .into_iter()
                .map(|(instance, power)| (instance, "P".to_owned(), power)),
        );
        Ok(observables)
    }

    /// Close an accepted point: record its committed event state, hold the
    /// result to its budget, then publish the point to the sample hook.
    ///
    /// Both accept paths end this way — the ordinary one and the force-accept
    /// recovery — and the order is the reason they share it. The hook is the
    /// live view of a running analysis, so the event state it publishes has to
    /// be the state this point committed; publishing before the snapshot would
    /// hand every consumer the previous point's digital and real values on
    /// every step but the first. Two copies of that sequence are two chances
    /// to get it wrong.
    #[allow(clippy::too_many_arguments)]
    fn commit_accepted_transient_point(
        &self,
        result: &mut TransientResult,
        rows: &TransientRows<'_>,
        circuit: &mut crate::circuit::CircuitData,
        time: Value,
        events: TransientEventCapture<'_>,
        mut retained_result_values: usize,
        abort: &dyn AbortSignal,
    ) -> Result<usize, SimulationError> {
        let TransientEventCapture {
            changes,
            points,
            record_traces,
            digital_snapshot,
            digital_event_codes,
            real_snapshot,
            digital_trace_indices,
            real_trace_indices,
            retained_event_nodes,
            sample_buses,
            hdl_variables,
        } = events;
        changes.clear();
        if record_traces {
            use crate::xspice::EventValue;
            use crate::xspice::event_trace::{EventTracePoint, settle_trace_points};
            circuit.drain_event_changes(points);
            // The accepted endpoint wins any same-time delta publications.
            // Keep snapshots for live samples as well as complete event traces.
            // An event the queue delivered a hair before its own instant
            // (`CmContext::is_due`) is published at that instant, so its node's
            // endpoint value, which is already the event's, stays out of the
            // way instead of dating the change at the endpoint.
            let ahead: Vec<(bool, usize)> = points
                .iter()
                .filter(|point| point.time > time)
                .map(|point| (matches!(point.value, EventValue::Real(_)), point.node))
                .collect();
            // Only a net something wrote since the last point can differ from
            // what that point published, so the snapshots and the endpoint
            // values are brought up to date for those nets alone. One that was
            // held back above is looked at again at the next point.
            let mut again: Vec<usize> = ahead.iter().map(|&(_, node)| node).collect();
            let ahead = |real: bool, node: usize| ahead.contains(&(real, node));
            for &node in circuit.changed_event_nets() {
                if let Some(value) = circuit.committed_digital_value(node) {
                    let code = DigitalEventCode(value.event_code());
                    publish_event_net(digital_snapshot, node, Some(value));
                    publish_event_net(digital_event_codes, node, Some(code));
                    if !ahead(false, node) {
                        points.push(EventTracePoint {
                            time,
                            node,
                            value: EventValue::Digital(value),
                        });
                    }
                }
                if let Some(value) = circuit.committed_real_value(node) {
                    let numeric = is_numeric_event_value(value);
                    publish_event_net(real_snapshot, node, numeric.then_some(value));
                    if !ahead(true, node) {
                        points.push(EventTracePoint {
                            time,
                            node,
                            value: EventValue::Real(value),
                        });
                    }
                    // A plain NaN equals nothing, itself included, so a trace
                    // records it anew at every point the net holds it.
                    if numeric && value.is_nan() {
                        again.push(node);
                    }
                }
            }
            for node in again {
                circuit.hold_event_net(node);
            }
            #[cfg(debug_assertions)]
            circuit.debug_assert_event_snapshots(
                digital_snapshot,
                real_snapshot,
                is_numeric_event_value,
            );
            settle_trace_points(points);
            for point in points.drain(..) {
                if let EventValue::Real(value) = point.value {
                    retained_result_values = retained_result_values.saturating_add(
                        hdl_variables.record_net_state(result, point.time, point.node, value),
                    );
                }
                let added = match point.value {
                    EventValue::Digital(value) => result.record_digital_snapshot(
                        point.time,
                        &[(point.node, value)],
                        digital_trace_indices,
                        retained_event_nodes,
                    ),
                    EventValue::Real(value) => result.record_real_snapshot(
                        point.time,
                        &[(point.node, value)],
                        real_trace_indices,
                        retained_event_nodes,
                    ),
                };
                if added != 0 {
                    use crate::abort_signal::{
                        DigitalEventCode, TransientEventChange, TransientEventValue,
                    };
                    changes.push(TransientEventChange {
                        time: point.time,
                        node: point.node,
                        value: match point.value {
                            EventValue::Digital(value) => {
                                TransientEventValue::Digital(DigitalEventCode(value.event_code()))
                            }
                            EventValue::Real(value) => TransientEventValue::Real(value),
                        },
                    });
                }
                retained_result_values = retained_result_values.saturating_add(added);
            }
            retained_result_values =
                retained_result_values.saturating_add(hdl_variables.record(result, circuit, time));
        }
        self.ensure_transient_result_limits(retained_result_values)?;
        abort.observe_transient_sample(result.observable_sample(
            rows.observed(),
            digital_event_codes,
            sample_buses,
            real_snapshot,
            Some(changes),
        ));
        Ok(retained_result_values)
    }

    /// The step ceiling the integrator runs under: the requested maximum,
    /// tightened by the circuit's own hint (transmission-line delays), the
    /// `.OPTIONS TIMEINT` bound and the configured maximum (CLI `--max-step`,
    /// product configuration, bindings; the core default is positive
    /// infinity, so an authored value never collides with an "unset"
    /// sentinel), and by the run itself.
    ///
    /// No step is longer than the run, so a ceiling past `TSTOP` limits
    /// nothing. The tolerances scaled from the ceiling would still grow with
    /// it: ngspice's minimum step is `1e-11` of it and its breakpoint merge
    /// window `1e-10`, so a `TMAX` of 10 s merged a 1 ns PULSE edge into t=0
    /// and one of 1e10 s merged every edge of a 2 ms run. A binding ceiling is
    /// unchanged.
    fn integration_max_step(
        &self,
        circuit: &crate::circuit::CircuitData,
        max_step: Value,
        tstop: Value,
    ) -> Value {
        let mut ceiling = circuit
            .transient_max_step_hint
            .map_or(max_step, |hint| max_step.min(hint));
        if let Some(bound) = self
            .config
            .transient_timeint_max_timestep
            .filter(|bound| bound.is_finite() && *bound > 0.0)
        {
            ceiling = ceiling.min(bound);
        }
        let configured = self.config.max_timestep;
        if configured.is_finite() && configured > 0.0 {
            ceiling = ceiling.min(configured);
        }
        if tstop.is_finite() && tstop > 0.0 {
            ceiling = ceiling.min(tstop);
        }
        ceiling
    }

    /// Run transient time-domain analysis
    ///
    /// Uses adaptive integration with automatic method switching (TrapGear).
    /// Trapezoidal integration is used normally for efficiency, but switches
    /// to Gear2/BDF2 when oscillations are detected for stability.
    ///
    /// For cancellable simulations, use [`Self::run_tran_with_abort`] instead.
    pub fn run_tran(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
    ) -> Result<TransientResult, SimulationError> {
        self.run_tran_with_abort(netlist, tstop, max_step, &NoAbort)
    }

    /// Return the exact discontinuity/event times authored by selected
    /// independent transient sources over `[0, tstop]`.
    ///
    /// This uses the same dialect-aware PULSE/PWL/PAT/default-resolution code
    /// and immutable external-PWL snapshots as the transient integrator. An
    /// empty `source_names` slice selects every independent source. Names are
    /// matched case-insensitively and unknown names are rejected rather than
    /// silently producing an incomplete event-aligned schedule.
    ///
    /// The returned schedule intentionally excludes internally generated
    /// switch, transmission-line, behavioral-expression, and XSPICE events;
    /// it is the source-event contract needed by analyses whose sampling is
    /// explicitly aligned to authored modulation sources. Cancellable and
    /// resource-bounded.
    pub fn transient_source_event_times_with_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        source_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        validate_transient_window(tstop, max_step)?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let engine = self.resolved_for_netlist(netlist);
        engine.transient_source_event_times_resolved(netlist, tstop, max_step, source_names, abort)
    }

    /// List every elaborated independent source with an authored transient
    /// waveform in deterministic canonical-name order.
    pub fn transient_source_names(
        &self,
        netlist: &Netlist,
    ) -> Result<Vec<String>, SimulationError> {
        self.transient_source_names_with_abort(netlist, &NoAbort)
    }

    /// Cancellable form of [`Self::transient_source_names`]. Names are the
    /// canonical, hierarchy-expanded circuit identities accepted by
    /// [`Self::validate_transient_source_names_with_abort`].
    pub fn transient_source_names_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<String>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Ok(Self::elaborated_transient_source_names(&circuit))
    }

    /// The tone list a driven periodic steady state of `netlist` binds: its
    /// complete set of elaborated time-varying sources, as
    /// [`Self::transient_source_names`] lists it.
    ///
    /// When there is no independent analog waveform, a linked HDL scheduler
    /// can drive the orbit. Bind all participating host instances together
    /// so source validation can authenticate the same circuit at execution.
    pub fn driven_pss_tone_sources(
        &self,
        netlist: &Netlist,
    ) -> Result<Vec<String>, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, &NoAbort)?;
        let names = Self::elaborated_transient_source_names(&circuit);
        if names.is_empty() {
            #[cfg(feature = "veriloga")]
            if circuit.has_mixed_signal_hosts() {
                return Self::pss_hdl_sources(&circuit, None);
            }
            Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Pss)?;
        }
        Ok(names)
    }

    #[cfg(feature = "veriloga")]
    fn pss_hdl_sources(
        circuit: &crate::circuit::CircuitData,
        period: Option<Value>,
    ) -> Result<Vec<String>, SimulationError> {
        if let Some(refusal) = super::analysis_capability::mixed_replay_refusal(
            circuit,
            super::CapabilityAnalysis::Pss,
            period,
        ) {
            return Err(refusal.into());
        }
        let mut names: Vec<_> = circuit
            .mixed_signal_hosts
            .iter()
            .map(|host| host.instance_name().to_owned())
            .collect();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        Ok(names)
    }

    fn elaborated_transient_source_names(circuit: &crate::circuit::CircuitData) -> Vec<String> {
        let holders = circuit.electronic_load_holders();
        let mut names = circuit
            .voltage_sources
            .transient_specs_named_with_pwl()
            .chain(circuit.current_sources.transient_specs_named_with_pwl())
            .map(|(name, _, _)| Self::source_name_as_written(&holders, name).to_owned())
            .collect::<Vec<_>>();
        names.sort_by(|left, right| {
            left.to_ascii_lowercase()
                .cmp(&right.to_ascii_lowercase())
                .then_with(|| left.cmp(right))
        });
        names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        names
    }

    /// Validate that every requested case-insensitive source name resolves to
    /// an elaborated independent source with an authored transient waveform.
    pub fn validate_transient_source_names_with_abort(
        &self,
        netlist: &Netlist,
        source_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Self::validated_transient_source_selection(&circuit, source_names)?;
        Ok(())
    }

    /// Validate the closed set of independent sources that defines a driven
    /// PSS period. Every elaborated time-varying source must be named, and each
    /// source must be strictly periodic and commensurate with `fundamental`.
    /// This prevents a Tones edit from becoming display-only while an omitted
    /// source continues to drive the numerical solve.
    pub fn validate_periodic_source_contract(
        &self,
        netlist: &Netlist,
        source_names: &[String],
        fundamental: Value,
    ) -> Result<(), SimulationError> {
        self.validate_periodic_source_contract_with_abort(
            netlist,
            source_names,
            fundamental,
            &NoAbort,
        )
    }

    /// Cancellable form of [`Self::validate_periodic_source_contract`].
    pub fn validate_periodic_source_contract_with_abort(
        &self,
        netlist: &Netlist,
        source_names: &[String],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        self.validate_pss_source_contract_with_abort(
            netlist,
            source_names,
            &crate::analysis::PssConfig::new(fundamental),
            abort,
        )
    }

    /// Validate the complete selected source set using the exact PSS grid
    /// and carrier that will resolve omitted waveform timing. The older
    /// frequency-only form uses the default PSS point count.
    pub fn validate_pss_source_contract_with_abort(
        &self,
        netlist: &Netlist,
        source_names: &[String],
        config: &crate::analysis::PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if !config.fundamental_freq.is_finite() || config.fundamental_freq <= 0.0 {
            return Err(SimulationError::Circuit(
                "periodic source fundamental must be finite and positive".to_owned(),
            ));
        }
        config.validate().map_err(SimulationError::Circuit)?;
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        let sources = circuit
            .voltage_sources
            .transient_specs_named_with_pwl()
            .chain(circuit.current_sources.transient_specs_named_with_pwl())
            .collect::<Vec<_>>();
        #[cfg(feature = "veriloga")]
        if sources.is_empty() && circuit.has_mixed_signal_hosts() {
            let expected = Self::pss_hdl_sources(&circuit, Some(config.period()))?;
            let mut selected: Vec<_> = source_names.iter().map(|name| name.trim()).collect();
            selected.sort_by_key(|name| name.to_ascii_lowercase());
            if selected.len() != expected.len()
                || selected
                    .iter()
                    .zip(&expected)
                    .any(|(a, b)| !a.eq_ignore_ascii_case(b))
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic source selection must name the complete linked HDL drive: {}",
                    expected.join(", ")
                )));
            }
            return Ok(());
        }
        let selected = Self::validated_transient_source_selection(&circuit, source_names)?;
        let available = sources
            .iter()
            .map(|(name, _, _)| name.to_ascii_lowercase())
            .collect::<std::collections::HashSet<_>>();
        if selected != available {
            let holders = circuit.electronic_load_holders();
            let mut omitted = sources
                .iter()
                .filter(|(name, _, _)| !selected.contains(&name.to_ascii_lowercase()))
                .map(|(name, _, _)| Self::source_name_as_written(&holders, name).to_owned())
                .collect::<Vec<_>>();
            omitted.sort_by_key(|name| name.to_ascii_lowercase());
            return Err(SimulationError::Circuit(format!(
                "periodic source selection must name the complete elaborated source set; omitted: {}",
                omitted.join(", ")
            )));
        }
        // Event shooting starts its orbit after the stabilization, so a
        // startup that has ended by then is no part of it.
        if super::pss_event::takes_event_shooting(&circuit) {
            return match super::pss_event::unrepeated_source(&circuit, config) {
                Some(refusal) => Err(refusal),
                None => Ok(()),
            };
        }
        let mut circuit = circuit;
        let basis = crate::circuit::SourceTimeBasis {
            tstep: config.period() / config.points_per_period as Value,
            tstop: config.period(),
        };
        basis.validate().map_err(SimulationError::Circuit)?;
        circuit.set_independent_source_context(
            basis,
            engine.source_rules(netlist),
            engine.config.resource_limits,
        );
        let grid_steps = Self::ensure_pss_source_contract(
            &circuit,
            config.period(),
            config.points_per_period,
            false,
            abort,
        )?;
        engine.pss_source_mesh(&circuit, config, grid_steps, abort)?;
        Ok(())
    }

    /// The name a source's reader wrote: an electronic load's private
    /// setpoint source goes by the load's name.
    fn source_name_as_written<'a>(holders: &[(&'a str, &'a str)], name: &'a str) -> &'a str {
        holders
            .iter()
            .find(|(holder, _)| *holder == name)
            .map_or(name, |(_, load)| *load)
    }

    /// Validate a source selection and answer it in the circuit's own names.
    /// An electronic load is selected by its name, which stands for the
    /// private source that carries its setpoint.
    fn validated_transient_source_selection(
        circuit: &crate::circuit::CircuitData,
        source_names: &[String],
    ) -> Result<std::collections::HashSet<String>, SimulationError> {
        let holders = circuit.electronic_load_holders();
        let available = circuit
            .voltage_sources
            .names
            .iter()
            .chain(&circuit.current_sources.names)
            .map(|name| name.to_ascii_lowercase())
            .collect::<std::collections::HashSet<_>>();
        let transient = circuit
            .voltage_sources
            .transient_specs_named_with_pwl()
            .chain(circuit.current_sources.transient_specs_named_with_pwl())
            .map(|(name, _, _)| name.to_ascii_lowercase())
            .collect::<std::collections::HashSet<_>>();
        let mut selected = std::collections::HashSet::with_capacity(source_names.len());
        for source in source_names {
            let normalized = source.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                return Err(SimulationError::Circuit(
                    "transient source selection contains an empty source name".to_string(),
                ));
            }
            let circuit_name = holders
                .iter()
                .find(|(_, load)| load.eq_ignore_ascii_case(&normalized))
                .map_or_else(
                    || normalized.clone(),
                    |(holder, _)| holder.to_ascii_lowercase(),
                );
            if !selected.insert(circuit_name.clone()) {
                return Err(SimulationError::Circuit(format!(
                    "transient source selection repeats independent source '{normalized}'"
                )));
            }
            if !available.contains(&circuit_name) {
                return Err(SimulationError::Circuit(format!(
                    "transient source selection references unknown independent source '{normalized}'"
                )));
            }
            if !transient.contains(&circuit_name) {
                return Err(SimulationError::Circuit(format!(
                    "transient source selection '{normalized}' has no time-varying waveform"
                )));
            }
        }
        Ok(selected)
    }

    fn transient_source_event_times_resolved(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        source_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let circuit = self.build_transient_circuit_with_abort(netlist, tstop, abort)?;
        let selected = Self::validated_transient_source_selection(&circuit, source_names)?;

        let hinted_max_step = self.integration_max_step(&circuit, max_step, tstop);
        let source_step_hint = Self::transient_source_step_hint(netlist, hinted_max_step);
        // This API enumerates authored events, not the integrator's merged
        // landing windows. Its strict comparison with the smallest positive
        // float deduplicates equal times while retaining every distinct
        // representable clock, even below the manager's default 1 fs tolerance.
        let mut breakpoints = BreakpointManager::new_with_tolerance(Value::from_bits(1));
        Self::collect_independent_source_breakpoints(
            &circuit,
            BreakpointWindow {
                tstop,
                tstep_hint: source_step_hint,
                timestep: self.config.resolved_transient_numerical_policy().timestep,
                rules: circuit.independent_source_rules(self.config.spice_dialect),
            },
            (!selected.is_empty()).then_some(&selected),
            &mut breakpoints,
            abort,
            self.config.resource_limits.max_result_values,
            SourceBreakpointGeometry::Authored,
        )?;
        Ok(breakpoints.times().to_vec())
    }

    /// Run transient analysis with abort signal for cancellation
    ///
    /// This method supports cooperative cancellation via the `AbortSignal` trait.
    /// The abort signal is checked every 1000 iterations for minimal overhead.
    ///
    /// # Arguments
    ///
    /// * `netlist` - The circuit netlist to simulate
    /// * `tstop` - Stop time for the simulation
    /// * `max_step` - Maximum timestep size
    /// * `abort` - Abort signal for cancellation (use `&NoAbort` if not needed)
    ///
    /// # Returns
    ///
    /// Returns simulation results up to the point of abort, or an error if aborted.
    /// An accepted model `$finish` completes at its retained transient point.
    /// Run it under its own model-run scope to receive that completion reason
    /// alongside the result.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use rspice_core::{Engine, AtomicAbort, AbortSignal};
    /// use std::sync::Arc;
    ///
    /// let abort = Arc::new(AtomicAbort::new());
    /// let abort_clone = Arc::clone(&abort);
    ///
    /// // In another thread: abort_clone.set();
    ///
    /// let result = engine.run_tran_with_abort(&netlist, 10e-3, 1e-6, &*abort);
    /// ```
    pub fn run_tran_with_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<TransientResult, SimulationError> {
        let startup_mode = Self::inferred_transient_startup_mode(netlist)?;
        self.run_tran_with_startup_mode_and_abort(netlist, tstop, max_step, startup_mode, abort)
    }

    /// Cancellable transient analysis with an explicit selected-card startup
    /// contract.
    pub fn run_tran_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        abort: &dyn AbortSignal,
    ) -> Result<TransientResult, SimulationError> {
        validate_transient_window(tstop, max_step)?;
        self.reset_convergence_quality();
        let engine = self.resolved_for_netlist(netlist);
        engine.run_tran_with_abort_resolved(netlist, tstop, max_step, startup_mode, abort)
    }

    /// Cancellable transient analysis that writes every accepted point to
    /// `sink` instead of keeping its waveforms.
    ///
    /// Each row is x (time), then every saved node voltage in node order and
    /// every saved branch current in branch order: the columns an in-memory
    /// run returns, value for value. The returned result carries everything
    /// else and leaves its time and waveform columns empty. The run calls
    /// `begin`, `row` and `amend_open_row`; this function then calls `end`
    /// with how the run ended. Each instance parameter the deck outputs is a
    /// constant column after the currents, named by its parameter with the
    /// device as its path. The `.FFT` spectra and lead-power outputs, which
    /// read the whole waveforms once the run ends, are left to the caller:
    /// [`Engine::finish_transient_from_rows`] completes them once the rows are
    /// read back.
    ///
    /// A sink that refuses a row for want of disk or memory stops the run at
    /// that accepted point: the run returns as far as it got, with the stop,
    /// and the sink is ended as stopped. A refusal before the first row, or
    /// any other refusal, is the run's error.
    pub fn run_tran_into_sink_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        abort: &dyn AbortSignal,
        sink: &mut dyn crate::result_sink::ResultSink,
    ) -> Result<SinkTransient, SimulationError> {
        validate_transient_window(tstop, max_step)?;
        self.reset_convergence_quality();
        let engine = self.resolved_for_netlist(netlist);
        engine
            .tran_into_sink(
                netlist,
                TransientRunWindow {
                    tstop,
                    max_step,
                    startup_mode,
                    dc_seed: None,
                    integral_trace: None,
                },
                sink_route::SinkRunPlan::to_stop(None, FinalCheckpointRetention::Discarded),
                abort,
                sink,
            )
            .map(|(run, _, _)| run)
    }

    /// [`Self::run_tran_with_abort`] writing every accepted point to `sink`, as
    /// [`Self::run_tran_into_sink_with_startup_mode_and_abort`] does: the run starts as the
    /// netlist's `.TRAN` cards select.
    pub fn run_tran_into_sink_with_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
        sink: &mut dyn crate::result_sink::ResultSink,
    ) -> Result<SinkTransient, SimulationError> {
        let startup_mode = Self::inferred_transient_startup_mode(netlist)?;
        self.run_tran_into_sink_with_startup_mode_and_abort(
            netlist,
            tstop,
            max_step,
            startup_mode,
            abort,
            sink,
        )
    }

    fn inferred_transient_startup_mode(
        netlist: &Netlist,
    ) -> Result<TransientStartupMode, SimulationError> {
        let mut selected = None;
        for analysis in &netlist.analyses {
            let AnalysisCommand::Tran { uic, .. } = analysis else {
                continue;
            };
            let mode = TransientStartupMode::from_uic(*uic);
            if selected.is_some_and(|existing| existing != mode) {
                return Err(SimulationError::Circuit(
                    "netlist contains both UIC and operating-point .TRAN cards; execute the selected card with an explicit TransientStartupMode"
                        .to_string(),
                ));
            }
            selected = Some(mode);
        }
        Ok(selected.unwrap_or(TransientStartupMode::OperatingPoint))
    }

    /// Elaborate a transient deck and return its typed checkpoint capability
    /// without running the solver.
    ///
    /// Honors `abort` cooperatively.
    pub fn preflight_transient_checkpoint_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<TransientCheckpointCapability, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        Self::transient_checkpoint_capability_for_circuit(&circuit, abort)
    }

    /// Run a transient and additionally return the end-of-run state
    /// checkpoint, for segmented long simulations: save it, then extend
    /// later with [`Engine::run_tran_resume`]. A model that ends the run with
    /// `$finish`, `$stop` or `$fatal` completes it there, and the run ends
    /// [`TransientEnd::Finished`], with no checkpoint to extend.
    ///
    /// Refused before any solver work when an owner of this deck's accepted
    /// state is not checkpointable, naming every such owner: the only consumer
    /// of a checkpoint is a resume, so an image that cannot be resumed is worth
    /// nothing, and a run that reported that only at `tstop` would have spent
    /// the whole run to say so. [`Engine::preflight_transient_checkpoint`]
    /// answers the same question without running.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_tran_checkpointed_with_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        let startup_mode = Self::inferred_transient_startup_mode(netlist)?;
        self.run_tran_checkpointed_with_startup_mode_and_abort(
            netlist,
            tstop,
            max_step,
            startup_mode,
            abort,
        )
    }

    /// Run a checkpointed transient using the startup mode of one explicitly
    /// selected `.TRAN` card.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_tran_checkpointed_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        validate_transient_window(tstop, max_step)?;
        let engine = self.resolved_for_netlist(netlist);
        engine
            .run_tran_resolved_with_resume(
                netlist,
                netlist,
                TransientRunWindow {
                    tstop,
                    max_step,
                    startup_mode,
                    dc_seed: None,
                    integral_trace: None,
                },
                abort,
                TransientResumePlan {
                    resume: None,
                    resume_validation: ResumeValidation::ExactNetlist,
                    final_checkpoint_retention: FinalCheckpointRetention::Retained,
                    scheduled_checkpoint_times: &[],
                    checkpoint_observer: None,
                    state_capture: None,
                    result_sink: None,
                },
            )
            .and_then(Self::require_retained_final_checkpoint)
    }

    fn require_retained_final_checkpoint(
        (result, checkpoint, _): (
            TransientResult,
            Option<TransientEnd>,
            Vec<ScheduledTransientCheckpoint>,
        ),
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        checkpoint.map_or_else(
            || {
                Err(SimulationError::Circuit(
                    "internal transient checkpoint retention contract was not fulfilled"
                        .to_string(),
                ))
            },
            |checkpoint| Ok((result, checkpoint)),
        )
    }

    /// Run one continuous transient and capture checkpoints at exact accepted
    /// solver points.
    ///
    /// The schedule does not add solver breakpoints. After each accepted step,
    /// the first due nominal time emits one checkpoint and all additional
    /// nominal times already due under Xyce's restart window are advanced
    /// without another file, matching Xyce 7.10. Keeping nominal filename time
    /// separate from actual accepted state time prevents checkpointing from
    /// perturbing the physical trajectory.
    ///
    /// A non-empty schedule is refused before any solver work when an owner of
    /// this deck's accepted state is not checkpointable, naming every such
    /// owner; [`Engine::preflight_transient_checkpoint_with_abort`] reports the same
    /// inventory without running.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_tran_checkpoint_schedule_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        checkpoint_times: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, Vec<ScheduledTransientCheckpoint>), SimulationError> {
        validate_transient_window(tstop, max_step)?;
        self.validate_transient_checkpoint_schedule(0.0, tstop, checkpoint_times)?;

        let engine = self.resolved_for_netlist(netlist);
        engine
            .run_tran_resolved_with_resume(
                netlist,
                netlist,
                TransientRunWindow {
                    tstop,
                    max_step,
                    startup_mode,
                    dc_seed: None,
                    integral_trace: None,
                },
                abort,
                TransientResumePlan {
                    resume: None,
                    resume_validation: ResumeValidation::ExactNetlist,
                    final_checkpoint_retention: FinalCheckpointRetention::Discarded,
                    scheduled_checkpoint_times: checkpoint_times,
                    checkpoint_observer: None,
                    state_capture: None,
                    result_sink: None,
                },
            )
            .map(|(result, _, checkpoints)| (result, checkpoints))
    }

    /// Continue a transient from a checkpoint to a later stop time.
    ///
    /// The checkpoint must come from the same netlist (fingerprint
    /// enforced). Continuation restores the captured linear-reactive state
    /// (capacitor/inductor integrator histories) and restarts integration at
    /// order one with absolute-time source evaluation. Higher-order integration
    /// resumes only after one real post-checkpoint interval has been accepted.
    /// Version-19 checkpoints restore accepted legacy-BJT/diode charge,
    /// limiter, terminal-current and engine-owned integration histories before
    /// that interval. Ordinary scalar lossless transmission-line histories are
    /// restored bit-exactly. Distributed
    /// LTRA/TXL and coupled-line runtimes fail closed until their complete
    /// convolution state has a versioned checkpoint contract.
    ///
    /// Seeded transient-random sources regenerate the same sample path when
    /// the resumed segment extends the original generation horizon.
    ///
    /// A resumed run under [`crate::config::SimulationConfig::locked_time_grid`] starts at the
    /// checkpoint time, which is its first sample whether or not the grid names
    /// it. See that field for what a seam off the grid costs a point-for-point
    /// comparison, and how to place the checkpoint so it does not.
    ///
    /// A checkpoint taken before a model's `$finish`, `$stop` or `$fatal`
    /// resumes to that finish, and the resumed run ends
    /// [`TransientEnd::Finished`].
    ///
    /// Honors `abort` cooperatively.
    pub fn run_tran_resume_with_abort(
        &self,
        netlist: &Netlist,
        checkpoint: &TransientCheckpoint,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        self.run_tran_resume_validated(
            netlist,
            checkpoint,
            tstop,
            max_step,
            abort,
            ResumeValidation::ExactNetlist,
        )
    }

    /// Continue an authored Xyce-style restart deck from a checkpoint.
    ///
    /// This API is intentionally separate from [`Engine::run_tran_resume_with_abort`].
    /// It permits only the differences inherent to a restart workflow: the
    /// `.TRAN` stop horizon and `.OPTIONS RESTART` file-management metadata.
    /// A collision-resistant semantic identity still binds circuit topology,
    /// values, sources, models, outputs, external dependency contents, and all
    /// trajectory-affecting transient controls. Checkpoints written before the
    /// restart identity was introduced fail closed.
    pub fn run_tran_restart_resume_with_abort(
        &self,
        netlist: &Netlist,
        checkpoint: &TransientCheckpoint,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        self.run_tran_resume_validated(
            netlist,
            checkpoint,
            tstop,
            max_step,
            abort,
            ResumeValidation::AuthoredRestart,
        )
    }

    fn run_tran_resume_validated(
        &self,
        netlist: &Netlist,
        checkpoint: &TransientCheckpoint,
        tstop: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
        validation: ResumeValidation,
    ) -> Result<(TransientResult, TransientEnd), SimulationError> {
        validate_transient_window(tstop, max_step)?;
        if !tstop.is_finite() || tstop <= checkpoint.time {
            return Err(SimulationError::Circuit(format!(
                "resume stop time {tstop:e} must exceed the checkpoint time {:e}",
                checkpoint.time
            )));
        }
        let startup_mode = checkpoint.startup_mode();

        let engine = self.resolved_for_netlist(netlist);
        engine
            .run_tran_resolved_with_resume(
                netlist,
                netlist,
                TransientRunWindow {
                    tstop,
                    max_step,
                    startup_mode,
                    dc_seed: None,
                    integral_trace: None,
                },
                abort,
                TransientResumePlan {
                    resume: Some(checkpoint),
                    resume_validation: validation,
                    final_checkpoint_retention: FinalCheckpointRetention::Retained,
                    scheduled_checkpoint_times: &[],
                    checkpoint_observer: None,
                    state_capture: None,
                    result_sink: None,
                },
            )
            .and_then(Self::require_retained_final_checkpoint)
    }

    #[inline]
    fn should_enable_nonlinear_source_ramp_cap(
        circuit: &crate::circuit::CircuitData,
        requires_conservative_nonlinear_limiting: bool,
    ) -> bool {
        // Native TXL and distributed-RLGC/LTRA scalar lines keep accepted-point
        // histories that are governed by transmission-line breakpoints/truncation.
        // Applying the generic nonlinear source-ramp cap to those decks forces
        // source-edge micro-steps that ngspice LTRA does not take.
        requires_conservative_nonlinear_limiting
            && !circuit
                .tlines
                .iter()
                .any(|tl| tl.has_txl_runtime() || tl.has_distributed_rlgc())
    }

    #[inline]
    fn requires_conservative_ngspice_breakpoint_restart(
        circuit: &crate::circuit::CircuitData,
        policy: TimestepPolicy,
    ) -> bool {
        circuit.has_b3soi_devices()
            || !circuit.coupled_tlines.is_empty()
            || (policy != TimestepPolicy::Ngspice
                && (!circuit.tlines.is_empty() || Self::has_hfet_devices(circuit)))
    }

    #[inline]
    fn has_hfet_devices(circuit: &crate::circuit::CircuitData) -> bool {
        circuit.jfets.iter().any(|device| {
            matches!(
                device.params.channel_model,
                crate::device::JfetChannelModel::Hfet1
            )
        })
    }

    #[inline]
    fn source_ramp_tracking_delta(
        circuit: &crate::circuit::CircuitData,
        configured: Value,
        policy: TimestepPolicy,
    ) -> Value {
        if policy != TimestepPolicy::Ngspice
            && Self::has_hfet_devices(circuit)
            && configured.is_finite()
            && configured > 0.0
        {
            configured.min(HFET_SOURCE_RAMP_TRACKING_DELTA)
        } else {
            configured
        }
    }

    fn should_record_transient_device_op_traces(netlist: &Netlist) -> bool {
        netlist
            .saves
            .signals
            .iter()
            .any(|signal| matches!(signal, SaveSignal::DeviceParam { .. }))
            || Self::needs_every_transient_device_op_trace(netlist)
    }

    /// Whether a transient output or measure reads any device value, whatever
    /// the save list names. A lead power is not one: it reads the lead
    /// currents [`lead_power::LeadPowerReads`] names.
    fn reads_transient_device_values(netlist: &Netlist) -> bool {
        let reads_value = |dependency: &crate::netlist::OutputSymbolDependency| {
            dependency.kind == OutputSymbolKind::Device
                && !lead_power::is_power_operator(&dependency.operator)
        };
        netlist
            .output_requests
            .iter()
            .any(|request| request.dependencies.iter().any(reads_value))
            || netlist.measurements.iter().any(|statement| {
                OutputAnalysisKind::from_keyword(&statement.analysis)
                    == Some(OutputAnalysisKind::Tran)
                    && measure_output_dependencies(statement)
                        .iter()
                        .any(reads_value)
            })
    }

    /// Whether something other than the save list reads the run's device
    /// traces, so every device value is recorded, not only the ones the list
    /// names.
    fn needs_every_transient_device_op_trace(netlist: &Netlist) -> bool {
        // An assertion on a device quantity reads its trace afterwards.
        netlist.assertions.iter().any(|assertion| match &assertion.check {
                crate::netlist::AssertCheck::Device { .. } => true,
                crate::netlist::AssertCheck::Expression {
                    expression: text, ..
                }
                | crate::netlist::AssertCheck::Condition { condition: text } => text.contains('@'),
                crate::netlist::AssertCheck::Sampled { .. } => false,
            })
            || netlist.output_requests.iter().any(|request| {
                request.dependencies.iter().any(|dependency| {
                    dependency.kind == OutputSymbolKind::Device
                        && is_device_lead_current_accessor(
                            &dependency.operator.to_ascii_uppercase(),
                        )
                })
            })
            || netlist.measurements.iter().any(|statement| {
                OutputAnalysisKind::from_keyword(&statement.analysis)
                    == Some(OutputAnalysisKind::Tran)
                    && measure_output_dependencies(statement)
                        .iter()
                        .any(|dependency| {
                            dependency.kind == OutputSymbolKind::Device
                                && is_device_lead_current_accessor(
                                    &dependency.operator.to_ascii_uppercase(),
                                )
                        })
            })
            || netlist.elements.iter().any(|element| {
                matches!(
                    &element.kind,
                    crate::netlist::ElementKind::Resistor {
                        instance_params,
                        model: Some(_),
                        ..
                    } if instance_params.iter().any(|(name, _)| {
                        name.eq_ignore_ascii_case("L") || name.eq_ignore_ascii_case("LENGTH")
                    }) && instance_params.iter().any(|(name, _)| {
                        name.eq_ignore_ascii_case("A") || name.eq_ignore_ascii_case("AREA")
                    })
                )
            })
            || netlist.elements.iter().any(|element| {
                matches!(
                    &element.kind,
                    crate::netlist::ElementKind::Capacitor {
                        value,
                        value_expr: Some(_),
                        ..
                    } if !value.is_finite()
                )
            })
            // Xyce nonlinear magnetic cores publish their hysteresis state
            // through the YMIN!KNAME device-op namespace.  Core state is
            // accepted-step dependent, so retain a trace whenever the
            // netlist contains a modeled Core coupling even when the deck
            // requests the probes through `.PRINT` rather than an explicit
            // `.SAVE @device[param]` card.  Multi-winding K-cards publish one
            // shared YMIN namespace entry for the whole group.
            || netlist.elements.iter().any(|element| {
                matches!(
                    &element.kind,
                    crate::netlist::ElementKind::Coupling {
                        inductors,
                        model: Some(_),
                        ..
                    } if !inductors.is_empty()
                )
            })
    }

    fn run_tran_with_abort_resolved(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        abort: &dyn AbortSignal,
    ) -> Result<TransientResult, SimulationError> {
        self.run_tran_resolved_with_resume(
            netlist,
            netlist,
            TransientRunWindow {
                tstop,
                max_step,
                startup_mode,
                dc_seed: None,
                integral_trace: None,
            },
            abort,
            TransientResumePlan {
                resume: None,
                resume_validation: ResumeValidation::ExactNetlist,
                final_checkpoint_retention: FinalCheckpointRetention::Discarded,
                scheduled_checkpoint_times: &[],
                checkpoint_observer: None,
                state_capture: None,
                result_sink: None,
            },
        )
        .map(|(result, _, _)| result)
    }

    /// Engine/circuit state that is accepted-step mutable but not yet part of
    /// the exact integration-runtime wire contract. A time-zero checkpoint is
    /// exempt: no accepted interval has advanced these stores, so rebuilding
    /// the authenticated startup phase reconstructs their canonical state.
    ///
    /// This flat, sorted list is what a checkpoint stores and what a resume
    /// compares against, so its exact contents are part of the checkpoint
    /// format. Callers that need to know *which* owner produced a message —
    /// the capability layer does, so that each one is reported under one
    /// source — take the split form below instead.
    fn exact_integration_runtime_resume_blockers(
        circuit: &crate::circuit::CircuitData,
        accepted_interval_count: usize,
    ) -> Vec<String> {
        let (mut blockers, extension) = Self::exact_integration_runtime_resume_blockers_by_owner(
            circuit,
            accepted_interval_count,
        );
        blockers.extend(extension);
        blockers.sort_unstable();
        blockers.dedup();
        blockers
    }

    /// The same inventory as
    /// [`Self::exact_integration_runtime_resume_blockers`], split into the
    /// messages the integration runtime owns and the messages an extension
    /// runtime owns.
    ///
    /// The stored list concatenates the two because a resume compares one
    /// string list; the classification exists only so a capability report can
    /// name the owner of each message once, rather than listing the extension
    /// ones twice under two sources.
    fn exact_integration_runtime_resume_blockers_by_owner(
        circuit: &crate::circuit::CircuitData,
        accepted_interval_count: usize,
    ) -> (Vec<String>, Vec<String>) {
        if accepted_interval_count == 0 {
            return (Vec::new(), Vec::new());
        }

        let blockers = Self::integration_runtime_resume_blocker_owners(circuit)
            .into_iter()
            .map(|(message, _)| message.to_string())
            .collect();
        // The mixed image owns the event network and all code-model state,
        // with or without an HDL design on that network.
        // Native models must explicitly declare a portable context contract.
        let extension = if circuit.has_event_driven_boundaries() {
            circuit.mixed_checkpoint_resume_blockers()
        } else {
            circuit.xspice_checkpoint_resume_blockers()
        };
        (blockers, extension)
    }

    /// The device families whose accepted-step state the integration runtime
    /// does not checkpoint yet, each with the first instance that holds it, in
    /// the order their messages are stored.
    fn integration_runtime_resume_blocker_owners(
        circuit: &crate::circuit::CircuitData,
    ) -> Vec<(&'static str, String)> {
        let thermal_resistor = circuit
            .resistors
            .thermal
            .iter()
            .position(Option::is_some)
            .map(|index| {
                circuit
                    .resistors
                    .names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("R{}", index + 1))
            });
        let b3soi = circuit
            .b3soi
            .devices
            .first()
            .map(|device| device.name.clone())
            .or_else(|| circuit.b3soi_fd.devices.first().map(|d| d.name.clone()))
            .or_else(|| circuit.b3soi_pd.devices.first().map(|d| d.name.clone()));
        let jiles_atherton = circuit.jiles_atherton_inductors.first().map(|binding| {
            circuit
                .inductors
                .names
                .get(binding.inductor_index)
                .cloned()
                .unwrap_or_else(|| format!("L{}", binding.inductor_index + 1))
        });
        let xyce_core = circuit.xyce_core_groups.first().map(|group| {
            group
                .core_output_name
                .rsplit_once('!')
                .map_or(group.core_output_name.as_str(), |(_, name)| name)
                .to_owned()
        });
        [
            (
                "VDMOS accepted transient integration history is not checkpointed",
                circuit.vdmoses.devices.first().map(|d| d.name.clone()),
            ),
            (
                "B3SOI DD/FD/PD accepted transient integration history is not checkpointed",
                b3soi,
            ),
            (
                "thermal resistor accepted temperature state is not checkpointed",
                thermal_resistor,
            ),
            (
                "multi-winding transformer accepted integration state is not checkpointed",
                circuit
                    .multi_winding_transformers
                    .first()
                    .map(|binding| binding.device.name.clone()),
            ),
            (
                "Jiles-Atherton accepted magnetic state is not checkpointed",
                jiles_atherton,
            ),
            (
                "Xyce nonlinear-core accepted magnetic state is not checkpointed",
                xyce_core,
            ),
        ]
        .into_iter()
        .filter_map(|(message, instance)| instance.map(|instance| (message, instance)))
        .collect()
    }

    /// Inspect one elaborated circuit for every state owner that can prove a
    /// future accepted transient checkpoint unresumable before solver work.
    ///
    /// Each message is reported under exactly one source, so a frontend that
    /// groups a report by owner sees each blocked owner once.
    pub(in crate::engine) fn transient_checkpoint_capability_for_circuit(
        circuit: &crate::circuit::CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<TransientCheckpointCapability, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Self::ensure_bjt_phase_causality(circuit, abort)?;
        Self::admitted_transient_checkpoint_capability_for_circuit(circuit, abort)
    }

    /// State-owner census after the caller has performed public admission.
    fn admitted_transient_checkpoint_capability_for_circuit(
        circuit: &crate::circuit::CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<TransientCheckpointCapability, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut blockers = Vec::new();
        // Each message is reported once, under one source, with the instance
        // it is about whenever an instance owns it, so a refusal can name it.
        let mut push = |source, message: String, instance: Option<&str>| {
            let blocker = TransientCheckpointBlocker::new(source, message);
            blockers.push(match instance {
                Some(instance) => blocker.for_instance(instance),
                None => blocker,
            });
        };

        for (index, line) in circuit.tlines.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Err(message) = line.checkpoint_state() {
                push(
                    TransientCheckpointBlockerSource::TransmissionLine,
                    message,
                    Some(&line.name),
                );
            }
        }
        for (index, line) in circuit.coupled_tlines.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            push(
                TransientCheckpointBlockerSource::TransmissionLine,
                format!(
                    "coupled transmission line '{}': convolution history is not checkpointable",
                    line.name
                ),
                Some(&line.name),
            );
        }

        // The native accepted-state capture, device by device, in its order.
        for diode in &circuit.diodes.devices {
            if let Err(message) = diode.accepted_nonlinear_checkpoint() {
                // A refusal names the authored diode, not its RSW sidewall twin.
                push(
                    TransientCheckpointBlockerSource::NativeNonlinearState,
                    message,
                    Some(diode.split_sidewall_owner().unwrap_or(&diode.name)),
                );
            }
        }
        for jfet in &circuit.jfets {
            if let Err(message) = jfet.accepted_nonlinear_checkpoint() {
                push(
                    TransientCheckpointBlockerSource::NativeNonlinearState,
                    message,
                    Some(&jfet.name),
                );
            }
        }
        for bjt in &circuit.bjts.devices {
            if let Err(message) = bjt.accepted_nonlinear_checkpoint() {
                push(
                    TransientCheckpointBlockerSource::NativeNonlinearState,
                    message,
                    Some(&bjt.name),
                );
            }
        }
        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if !(bjt.uses_legacy_gummel_poon()
                || (bjt.uses_vbic_dynamic_charges() && bjt.mna_promoted()))
            {
                push(
                    TransientCheckpointBlockerSource::JunctionHistory,
                    format!(
                        "BJT '{}' transient history is not checkpointable; its runtime requires a legacy Gummel-Poon or promoted VBIC history contract",
                        bjt.name
                    ),
                    Some(&bjt.name),
                );
            }
        }

        if let Err(message) = circuit.generated_veriloga_checkpoint_states() {
            push(
                TransientCheckpointBlockerSource::ExtensionState,
                message,
                None,
            );
        }
        #[cfg(feature = "veriloga")]
        if let Err(message) = circuit.runtime_veriloga_checkpoint_states() {
            push(
                TransientCheckpointBlockerSource::ExtensionState,
                message,
                None,
            );
        }

        // What a checkpoint taken after any accepted step would carry. The
        // XSPICE and mixed-host messages are part of the accepted-runtime
        // inventory the checkpoint stores, but they are extension state, not
        // integration state, so they are reported here under that one source
        // (the inventory `exact_integration_runtime_resume_blockers_by_owner`
        // stores is the same split).
        let mixed = circuit.has_event_driven_boundaries();
        for instance in &circuit.xspice_instances {
            let message = if mixed {
                instance.runtime_checkpoint_resume_blocker()
            } else {
                instance.checkpoint_resume_blocker()
            };
            if let Some(message) = message {
                push(
                    TransientCheckpointBlockerSource::ExtensionState,
                    message,
                    Some(&instance.name),
                );
            }
        }
        for (message, instance) in Self::integration_runtime_resume_blocker_owners(circuit) {
            push(
                TransientCheckpointBlockerSource::IntegrationRuntime,
                message.to_owned(),
                Some(&instance),
            );
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(TransientCheckpointCapability::from_blockers(blockers))
    }

    /// Whether [`Self::capture_scheduled_checkpoint_if_due`] captures at
    /// `accepted_time`.
    ///
    /// The capture needs the runtime resume-blocker inventory and the
    /// DampedNewton boundary image, and both are rebuilt from the whole
    /// circuit: the inventory formats one string per stateful XSPICE
    /// instance. An accepted point asks this first and builds them only when
    /// a checkpoint is actually due, which on a run without a schedule is
    /// never; building them at every point cost a quarter of a gate-level
    /// transient.
    fn scheduled_checkpoint_is_due(
        scheduled_times: &[Value],
        cursor: usize,
        accepted_time: Value,
    ) -> bool {
        scheduled_times
            .get(cursor)
            .is_some_and(|&requested| xyce_restart_schedule_is_due(accepted_time, requested))
    }

    fn capture_scheduled_checkpoint_if_due(
        &self,
        point: ScheduledCheckpointPoint<'_>,
        identity: ScheduledCheckpointIdentity<'_>,
        state: ScheduledCheckpointState<'_>,
        integration: ScheduledCheckpointIntegration<'_>,
        histories: ScheduledCheckpointHistories<'_>,
        sink: ScheduledCheckpointSink<'_>,
    ) -> Result<(), SimulationError> {
        let ScheduledCheckpointSink {
            retained_result_values,
            retained_scheduled_checkpoint_values,
            retained_scheduled_transport_bytes,
            captured,
            observer,
        } = sink;
        let ScheduledCheckpointHistories {
            bsim3_history,
            bsim4_history,
            mosfet_history,
            jfet_history,
            bjt_history,
            diode_history,
            vbic_snapshot_cache,
            accepted_integration_runtime_capture,
        } = histories;
        let ScheduledCheckpointIntegration {
            integration_max_step,
            integration_continuation,
            integration_stop_time,
            pending_tline_arrivals,
            breakpoints,
            floor_grid,
            event_restart,
        } = integration;
        let ScheduledCheckpointState {
            fft_history,
            solution,
            published,
            circuit,
            matrix,
            startup_mode,
        } = state;
        let ScheduledCheckpointIdentity {
            fingerprint,
            netlist_identity,
            restart_identity,
            simulation_identity,
        } = identity;
        let ScheduledCheckpointPoint {
            scheduled_times,
            cursor,
            checkpoint_netlist,
            accepted_time,
            design_finished,
        } = point;
        if design_finished {
            return Ok(());
        }
        self.ensure_result_values(
            retained_result_values.saturating_add(*retained_scheduled_checkpoint_values),
        )?;
        let Some(&requested_time) = scheduled_times.get(*cursor) else {
            return Ok(());
        };
        if !xyce_restart_schedule_is_due(accepted_time, requested_time) {
            return Ok(());
        }
        let at_integration_endpoint = accepted_time >= integration_stop_time
            || integration_stop_time - accepted_time
                <= crate::numerics::integration::XYCE_BREAKPOINT_TOLERANCE;
        let integration_continuation = if at_integration_endpoint {
            None
        } else {
            integration_continuation
        };
        self.ensure_transport_history_copy(bjt_history, *retained_scheduled_transport_bytes)?;
        let accepted_junction_history =
            Self::capture_accepted_junction_transient_history_checkpoint(
                circuit,
                crate::engine::transient::AcceptedJunctionHistories {
                    bjt_history,
                    diode_history,
                    jfet_history,
                    vbic_snapshot_cache,
                    bsim3_history,
                    bsim4_history,
                    mosfet_history,
                },
            )?;
        let restart_normalized = at_integration_endpoint
            || integration_continuation
                .is_some_and(|continuation| continuation.xyce_breakpoint_restart_pending);
        let accepted_junction_history = if restart_normalized {
            if accepted_junction_history.resume_blockers.is_empty() {
                Self::normalize_accepted_junction_transient_history_checkpoint_for_order_one(
                    circuit,
                    accepted_junction_history,
                    0.0,
                )
                .map_err(SimulationError::Circuit)?
            } else {
                accepted_junction_history
            }
        } else {
            accepted_junction_history
        };
        let linearized_startup = accepted_integration_runtime_capture.linearized_startup;
        let lte_estimator = accepted_integration_runtime_capture.lte_estimator;
        let accepted_integration_runtime = if restart_normalized {
            AcceptedIntegrationRuntime::RestartNormalized(
                RestartNormalizedIntegrationRuntimeCheckpoint::capture(
                    accepted_time,
                    RestartNormalizedIntegrationRuntimeCapture {
                        lte_warmup_skips: accepted_integration_runtime_capture.lte_warmup_skips,
                        force_accept_cooldown: accepted_integration_runtime_capture
                            .force_accept_cooldown,
                        livelock_streak: accepted_integration_runtime_capture.livelock_streak,
                        livelock_last_restart_time: accepted_integration_runtime_capture
                            .livelock_last_restart_time,
                        accepted_interval_count: accepted_integration_runtime_capture
                            .accepted_interval_count,
                        damped_first_solver_call: accepted_integration_runtime_capture
                            .damped_first_solver_call,
                        damped_status: accepted_integration_runtime_capture.damped_status,
                        retry_count: accepted_integration_runtime_capture.retry_count,
                        xyce_step_failure_count: accepted_integration_runtime_capture
                            .xyce_step_failure_count,
                        stale_accept_count: accepted_integration_runtime_capture.stale_accept_count,
                        resume_blockers: accepted_integration_runtime_capture.resume_blockers,
                    },
                )
                .map_err(SimulationError::Circuit)?,
            )
        } else {
            AcceptedIntegrationRuntime::Exact(Box::new(
                AcceptedIntegrationRuntimeCheckpoint::capture(
                    solution,
                    accepted_time,
                    accepted_integration_runtime_capture,
                )
                .map_err(SimulationError::Circuit)?,
            ))
        };
        let checkpoint = TransientCheckpoint::capture_resumable(
            checkpoint_netlist,
            &self.config,
            CheckpointIdentity {
                fingerprint,
                netlist_identity: netlist_identity.to_owned(),
                restart_identity: restart_identity.clone(),
                simulation_identity: simulation_identity.to_owned(),
            },
            CheckpointState {
                time: accepted_time,
                solution,
                circuit,
                startup_mode,
            },
            CheckpointIntegrationState {
                integration_max_step: Some(integration_max_step),
                integration_continuation,
                pending_tline_arrivals,
                edge_completions: &breakpoints.edge_completion_schedule(accepted_time),
                requested_breakpoints: &breakpoints.model_request_schedule(accepted_time),
                requested_landings: &breakpoints.model_landing_schedule(accepted_time),
                floor_grid,
                event_restart,
            },
            AcceptedTransientRuntime {
                accepted_solver_state: Some(
                    matrix
                        .capture_solver_checkpoint()
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?,
                ),
                linearized_startup,
                accepted_junction_history,
                accepted_integration_runtime,
            },
            Some(lte_estimator),
        )
        .map_err(SimulationError::Circuit)?
        .with_fft_history(fft_history.cloned())
        .with_published_row(
            published
                .map(checkpoint::PublishedRow::last_of)
                .transpose()
                .map_err(SimulationError::Circuit)?,
        );
        let retained_checkpoint_values = checkpoint.retained_value_count().saturating_add(1);
        self.ensure_result_values(
            retained_result_values
                .saturating_add(*retained_scheduled_checkpoint_values)
                .saturating_add(retained_checkpoint_values),
        )?;
        let point = ScheduledTransientCheckpoint {
            nominal_time: requested_time,
            checkpoint,
        };
        if let Some(observer) = observer {
            observer(&point)?;
        } else {
            *retained_scheduled_transport_bytes = retained_scheduled_transport_bytes
                .saturating_add(point.checkpoint.transport_allocated_bytes());
            captured.push(point);
            *retained_scheduled_checkpoint_values =
                retained_scheduled_checkpoint_values.saturating_add(retained_checkpoint_values);
        }
        *cursor += 1;
        while scheduled_times
            .get(*cursor)
            .is_some_and(|time| xyce_restart_schedule_is_due(accepted_time, *time))
        {
            *cursor += 1;
        }
        Ok(())
    }

    /// Every transient entry point funnels through here, so this is where a
    /// rejectable iterate stops being one.
    ///
    /// The Newton loop words its own exhaustion
    /// (`exhausted_nonfinite_trial_error`), but the startup solve runs before
    /// that loop exists and reports through the DC convergence ladder, which
    /// keeps the classification. Both reach the caller here.
    /// See [`SimulationError::into_exhausted_circuit_error`].
    fn run_tran_resolved_with_resume(
        &self,
        netlist: &Netlist,
        checkpoint_netlist: &Netlist,
        window: TransientRunWindow<'_>,
        abort: &dyn AbortSignal,
        plan: TransientResumePlan<'_>,
    ) -> Result<
        (
            TransientResult,
            Option<TransientEnd>,
            Vec<ScheduledTransientCheckpoint>,
        ),
        SimulationError,
    > {
        self.solved_tran_resolved_with_resume(netlist, checkpoint_netlist, window, abort, plan)
            .map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// Prepare transient construction before entering the integration frame.
    /// `resume` injects a checkpointed
    /// state (time, solution, reactive histories) instead of the fresh
    /// initial solution — numerically a breakpoint restart at the
    /// checkpoint time. The final checkpoint is captured only when the public
    /// caller retains it; scheduled APIs retain or immediately deliver their
    /// snapshots without materializing an otherwise discarded endpoint copy.
    fn solved_tran_resolved_with_resume(
        &self,
        netlist: &Netlist,
        checkpoint_netlist: &Netlist,
        window: TransientRunWindow<'_>,
        abort: &dyn AbortSignal,
        plan: TransientResumePlan<'_>,
    ) -> Result<
        (
            TransientResult,
            Option<TransientEnd>,
            Vec<ScheduledTransientCheckpoint>,
        ),
        SimulationError,
    > {
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        // `.IC`/`.NODESET` validation and the scoped-directive flatten are the
        // same work for every hint collector this run reaches: the t=0 startup
        // solve and each of its stepping retries, the UIC override pass, and
        // the hint-active probe. Doing it once here is the difference between
        // one elaboration and one per collector.
        let _startup_directives = self.startup_directive_scope(netlist);
        fft::preflight(self, netlist, window.tstop, abort)?;
        if let Some(checkpoint) = plan.resume {
            Self::validate_checkpoint_noise(netlist, checkpoint)?;
        }
        let trapezoidal_xmu =
            if self.config.resolved_transient_numerical_policy().timestep == TimestepPolicy::Xyce {
                0.5
            } else {
                netlist.options.xmu.unwrap_or(0.5)
            };
        let modified_trapezoidal_coefficients =
            CompanionCoefficients::trapezoidal_with_xmu(trapezoidal_xmu).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "XMU must be finite and within [0, 0.5], found {trapezoidal_xmu}"
                ))
            })?;
        let resume_continuation = if let Some(checkpoint) = plan.resume {
            match plan.resume_validation {
                ResumeValidation::ExactNetlist => {
                    checkpoint.validate_for_with_config(checkpoint_netlist, &self.config)
                }
                ResumeValidation::AuthoredRestart => {
                    checkpoint.validate_for_restart_with_config(checkpoint_netlist, &self.config)
                }
            }
            .map_err(SimulationError::Circuit)?;
            checkpoint
                .validate_recorded_integration_max_step()
                .map_err(SimulationError::Circuit)?;
            checkpoint
                .validated_integration_continuation()
                .map_err(SimulationError::Circuit)?
        } else {
            None
        };
        let circuit = match plan
            .state_capture
            .and_then(state_capture::TransientStateCapture::start)
        {
            Some(image) => crate::circuit::CircuitData::clone(&image.circuit),
            None => match plan
                .state_capture
                .and_then(state_capture::TransientStateCapture::take_built)
            {
                Some(built) => *built,
                None => self.build_transient_circuit_with_abort(netlist, window.tstop, abort)?,
            },
        };
        if let Some(seed) = window.dc_seed {
            seed.validate_for_circuit(&circuit)?;
        }
        // An instance parameter cannot move during the run, so it is read
        // once from the circuit as built rather than recorded at every step.
        let instance_parameters = circuit.requested_static_instance_parameters(netlist);
        let lead_power = lead_power::requested_lead_power(netlist)?;
        // A run writing to a result sink writes its instance parameters as
        // constant columns of its rows; its `.FFT` spectra and lead power read
        // the whole waveforms, which its caller completes once it has read
        // the rows back (`Engine::finish_transient_from_rows`).
        let writes_to_sink = plan.result_sink.is_some();
        let (mut result, end, checkpoints) = self.run_tran_prepared(
            netlist,
            checkpoint_netlist,
            window,
            abort,
            plan,
            PreparedTransientCircuit {
                circuit,
                modified_trapezoidal_coefficients,
                resume_continuation,
            },
        )?;
        if !writes_to_sink {
            result.record_static_instance_parameters(&instance_parameters);
            lead_power::record_lead_power(&lead_power, &mut result);
        }
        Ok((result, end, checkpoints))
    }

    // Keep the large integration frame separate from model compilation even
    // when an optimizer would otherwise inline across this preparation boundary.
    #[inline(never)]
    fn run_tran_prepared(
        &self,
        netlist: &Netlist,
        checkpoint_netlist: &Netlist,
        window: TransientRunWindow<'_>,
        abort: &dyn AbortSignal,
        plan: TransientResumePlan<'_>,
        prepared: PreparedTransientCircuit,
    ) -> Result<
        (
            TransientResult,
            Option<TransientEnd>,
            Vec<ScheduledTransientCheckpoint>,
        ),
        SimulationError,
    > {
        Self::ensure_bjt_phase_causality(&prepared.circuit, abort)?;
        #[cfg(feature = "veriloga")]
        if netlist.options.transient_noise.is_some() {
            device_noise::processes::refuse_noise_that_reads_held_operators(&prepared.circuit)?;
        }
        // Only a checkpoint states the run's identity, and stating it reads the whole netlist
        // (on a million devices, seconds before the operating point that Stop could not
        // interrupt): a run that keeps no checkpoint never computes it.
        let identity = if plan.final_checkpoint_retention.is_retained()
            || !plan.scheduled_checkpoint_times.is_empty()
        {
            CheckpointIdentity {
                fingerprint: netlist_fingerprint(checkpoint_netlist),
                netlist_identity: netlist_checkpoint_identity(checkpoint_netlist),
                restart_identity: restart_checkpoint_identity(checkpoint_netlist),
                simulation_identity: simulation_checkpoint_identity(&self.config),
            }
        } else {
            CheckpointIdentity::unstated()
        };
        let admitted = AdmittedTransientCircuit { prepared, identity };
        self.run_tran_admitted(netlist, checkpoint_netlist, window, abort, plan, admitted)
    }

    /// The production integration body, after public capability admission.
    /// Private qualification exercises this same body before expanding admission.
    #[inline(never)]
    fn run_tran_admitted(
        &self,
        netlist: &Netlist,
        checkpoint_netlist: &Netlist,
        window: TransientRunWindow<'_>,
        abort: &dyn AbortSignal,
        plan: TransientResumePlan<'_>,
        admitted: AdmittedTransientCircuit,
    ) -> Result<
        (
            TransientResult,
            Option<TransientEnd>,
            Vec<ScheduledTransientCheckpoint>,
        ),
        SimulationError,
    > {
        let AdmittedTransientCircuit {
            prepared:
                PreparedTransientCircuit {
                    mut circuit,
                    modified_trapezoidal_coefficients,
                    resume_continuation,
                },
            identity:
                CheckpointIdentity {
                    fingerprint,
                    netlist_identity,
                    restart_identity,
                    simulation_identity,
                },
        } = admitted;
        let TransientRunWindow {
            tstop,
            max_step,
            startup_mode,
            dc_seed,
            integral_trace,
        } = window;
        let requested_stop = tstop;
        let TransientResumePlan {
            resume,
            resume_validation: _,
            final_checkpoint_retention,
            scheduled_checkpoint_times,
            checkpoint_observer,
            state_capture,
            result_sink,
        } = plan;
        // A segment continues a live image the way a resume continues its
        // checkpoint: every startup step a resume skips, it skips too, and the
        // integration leaves the image's time as from a breakpoint.
        let image = state_capture.and_then(state_capture::TransientStateCapture::start);
        let resumed = resume.is_some() || image.is_some();
        let mut scheduled_checkpoints = Vec::with_capacity(if checkpoint_observer.is_some() {
            0
        } else {
            scheduled_checkpoint_times.len()
        });
        let mut scheduled_checkpoint_cursor = 0_usize;
        let mut retained_scheduled_checkpoint_values = 0_usize;
        let mut retained_scheduled_transport_bytes = 0_usize;
        let record_xspice_event_traces = !matches!(
            netlist.options.xspice_event_trace_save,
            Some(crate::netlist::EventSaveSelection::None)
        );
        // A metered Verilog-A terminal is read as a device trace, whichever
        // spelling (`@x1[iout]`, `x1:iout`, `IA(x1)`) put the meter there.
        // A transistor's lead power is summed from the lead currents it
        // reports.
        let power_values = lead_power::LeadPowerReads::of(netlist)?
            .map(|reads| reads.device_values().to_vec())
            .unwrap_or_default();
        // A module variable a deck reads is a device trace too.
        let reads_module_values = !circuit.veriloga_terminal_meters().is_empty()
            || !circuit.veriloga_variable_reads().is_empty();
        let record_device_op_traces = Self::should_record_transient_device_op_traces(netlist)
            || !power_values.is_empty()
            || reads_module_values;
        // A run that records device values for its save list and its lead
        // powers alone keeps the ones they name.
        let saved_device_ops = (record_device_op_traces
            && !Self::needs_every_transient_device_op_trace(netlist)
            && !Self::reads_transient_device_values(netlist)
            && !reads_module_values)
            .then(|| SavedDeviceOps::new(&netlist.saves).keeping(power_values));
        let saved_device_ops = saved_device_ops.as_ref();
        // Pre-simulation effects also belong to models with no matrix unknowns.
        // Run them before the empty-circuit shortcut can manufacture a trace.
        if !resumed {
            if startup_mode.is_uic() {
                circuit.begin_veriloga_analysis(2)
            } else {
                circuit.begin_veriloga_analysis_in_phase(
                    2,
                    rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
                )
            }
            .map_err(SimulationError::Circuit)?;
            Self::deliver_initial_analog_tasks(&mut circuit, abort)?;
            #[cfg(feature = "veriloga")]
            circuit.start_mixed_digital_execution()?;
        }
        if final_checkpoint_retention.is_retained() || !scheduled_checkpoint_times.is_empty() {
            // A deck this build understands, asking for a checkpoint it cannot
            // produce: a capability refusal, not a malformed circuit, and one
            // a frontend reports against the roadmap rather than back at the
            // author.
            let capability =
                Self::admitted_transient_checkpoint_capability_for_circuit(&circuit, abort)?;
            capability.require_resumable().map_err(|detail| {
                let refusal = crate::engine::UnsupportedCapabilityError::new(
                    "analysis.tran.checkpoint_capability",
                    detail,
                )
                .for_analysis_kind(crate::identity::AnalysisKind::Tran);
                SimulationError::from(match capability.blocking_instance() {
                    Some(instance) => refusal.for_instance(instance),
                    None => refusal,
                })
            })?;
        }
        // A steady-state run with nothing to count cycles by is refused before it is solved.
        let mut steady = steady_state::SteadyStateMonitor::new(
            netlist,
            &circuit,
            tstop,
            steady_state::SteadyStateTolerances {
                reltol: self.voltage_reltol(),
                vntol: self.voltage_abstol(),
                abstol: self.current_abstol(),
                landing: 0.0,
            },
        )?;
        // A deck asking for an efficiency report keeps every device's energy.
        let mut energy =
            energy_ledger::EnergyMeter::new(netlist, &circuit, tstop, self.voltage_reltol())?;
        // A .WAVE signal that names nothing the circuit has, or a file larger than a WAV file
        // holds, is refused before the run is solved.
        let wave_outputs = if netlist.wave_files.is_empty() {
            None
        } else {
            let nodes = circuit.node_names_sorted();
            let solved_branches = circuit.branch_names_sorted();
            wave_out::WaveOutputs::new(
                self,
                netlist,
                wave_out::WaveNames {
                    nodes: &nodes,
                    solved_branches: &solved_branches,
                    circuit: &circuit,
                    bodies: InstanceBodies::new(netlist),
                },
                tstop,
                abort,
            )?
            .map(std::cell::RefCell::new)
        };
        if circuit.num_nodes() == 0
            && circuit.num_branches() == 0
            && !circuit.has_any_veriloga_devices()
        {
            let mut result = TransientResult {
                instance_unknowns: Vec::new(),
                potential_units: Vec::new(),
                voltage_impulses: None,
                current_impulses: None,
                time: vec![0.0],
                step_sizes: vec![0.0],
                voltages: Vec::new(),
                branch_currents: Vec::new(),
                num_nodes: 0,
                node_names: Vec::new(),
                branch_names: Vec::new(),
                digital_traces: Vec::new(),
                digital_buses: Vec::new(),
                real_traces: Vec::new(),
                hdl_sources: Vec::new(),
                event_only_nodes: Vec::new(),
                unsaved_device_ops: Vec::new(),
                device_op_traces: Vec::new(),
                store_traces: Vec::new(),
                steady_state: None,
                energy: None,
                wave_files: Vec::new(),
                fft_results: Vec::new(),
            };
            if scheduled_checkpoint_times.iter().any(|time| *time != 0.0) {
                return Err(SimulationError::Circuit(
                    "a topology-free transient cannot produce positive-time scheduled checkpoints"
                        .to_string(),
                ));
            }
            if let Some(sink) = result_sink {
                // Its one row, t = 0 with no saved value, goes to the sink.
                let mut sink = sink.borrow_mut();
                let mut rows = TransientRows::to_sink(TransientRowLayout::default(), &mut *sink);
                let schema = rows.layout().schema(&[], &[], &[], &[]);
                rows.begin(&schema)?;
                rows.push(0.0)?;
                rows.start()?;
                result.time.clear();
            }
            let final_checkpoint = if final_checkpoint_retention.is_retained()
                || !scheduled_checkpoint_times.is_empty()
            {
                let checkpoint = TransientCheckpoint::capture_resumable(
                    checkpoint_netlist,
                    &self.config,
                    CheckpointIdentity {
                        fingerprint,
                        netlist_identity,
                        restart_identity,
                        simulation_identity,
                    },
                    CheckpointState {
                        time: 0.0,
                        solution: &[],
                        circuit: &circuit,
                        startup_mode,
                    },
                    CheckpointIntegrationState {
                        integration_max_step: Some(max_step),
                        integration_continuation: None,
                        pending_tline_arrivals: &[],
                        edge_completions:
                            &crate::numerics::integration::EdgeCompletionSchedule::default(),
                        requested_breakpoints: &[],
                        requested_landings: &[],
                        floor_grid: FloorLandingGrid::default(),
                        event_restart: None,
                    },
                    AcceptedTransientRuntime {
                        accepted_solver_state: None,
                        linearized_startup: startup_mode.is_uic(),
                        accepted_junction_history: AcceptedJunctionTransientHistoryCheckpoint {
                            available: true,
                            ..AcceptedJunctionTransientHistoryCheckpoint::default()
                        },
                        accepted_integration_runtime: AcceptedIntegrationRuntime::RestartNormalized(
                            RestartNormalizedIntegrationRuntimeCheckpoint::capture(
                                0.0,
                                RestartNormalizedIntegrationRuntimeCapture {
                                    lte_warmup_skips: 0,
                                    force_accept_cooldown: 0,
                                    livelock_streak: 0,
                                    livelock_last_restart_time: None,
                                    accepted_interval_count: 0,
                                    damped_first_solver_call: true,
                                    damped_status: None,
                                    retry_count: 0,
                                    xyce_step_failure_count: 0,
                                    stale_accept_count: 0,
                                    resume_blockers: &[],
                                },
                            )
                            .map_err(SimulationError::Circuit)?,
                        ),
                    },
                    None,
                )
                .map_err(SimulationError::Circuit)?;
                let scheduled_checkpoint_values =
                    checkpoint.retained_value_count().saturating_add(1);
                let final_checkpoint = if let (Some(observer), Some(&nominal_time)) =
                    (checkpoint_observer, scheduled_checkpoint_times.first())
                {
                    self.ensure_result_values(
                        Self::transient_result_value_count(&result)
                            .saturating_add(scheduled_checkpoint_values),
                    )?;
                    let point = ScheduledTransientCheckpoint {
                        nominal_time,
                        checkpoint,
                    };
                    observer(&point)?;
                    final_checkpoint_retention
                        .is_retained()
                        .then_some(point.checkpoint)
                } else if final_checkpoint_retention.is_retained() {
                    scheduled_checkpoints.extend(scheduled_checkpoint_times.iter().map(
                        |&nominal_time| ScheduledTransientCheckpoint {
                            nominal_time,
                            checkpoint: checkpoint.clone(),
                        },
                    ));
                    Some(checkpoint)
                } else if let Some(&nominal_time) = scheduled_checkpoint_times.first() {
                    // A topology-free schedule can contain only its t=0
                    // checkpoint. Transfer the owned value into the returned
                    // schedule instead of briefly materializing an uncharged
                    // endpoint duplicate.
                    scheduled_checkpoints.push(ScheduledTransientCheckpoint {
                        nominal_time,
                        checkpoint,
                    });
                    None
                } else {
                    None
                };
                retained_scheduled_checkpoint_values =
                    scheduled_checkpoint_values.saturating_mul(scheduled_checkpoints.len());
                final_checkpoint
            } else {
                None
            };
            if result_sink.is_none() {
                result.fft_results = fft::evaluate(self, netlist, &result, tstop, abort)?;
            }
            self.ensure_result_values(
                Self::transient_result_value_count(&result)
                    .saturating_add(retained_scheduled_checkpoint_values)
                    .saturating_add(
                        final_checkpoint
                            .as_ref()
                            .map_or(0, TransientCheckpoint::retained_value_count),
                    ),
            )?;
            return Ok((
                result,
                final_checkpoint.map(TransientEnd::Checkpoint),
                scheduled_checkpoints,
            ));
        }
        Self::ensure_supported_transient_dynamic_charges(&circuit)?;
        let hinted_max_step = self.integration_max_step(&circuit, max_step, tstop);
        // The startup's operating point solves a line without series
        // resistance on a private pair of port currents. The pairs
        // seed the lines' first waves and are given back before the steps,
        // which carry no line currents.
        let dc_line_pairs = if resumed || startup_mode.is_uic() {
            None
        } else {
            circuit.allocate_dc_line_branches()
        };
        let mut matrix = if circuit.matrix_size() == 0 {
            Self::model_observation_matrix()?
        } else {
            self.build_matrix(&circuit)?
        };
        circuit.link_indices(&matrix);
        if self.phase_timings().is_some() {
            matrix.enable_phase_timing();
        }

        let source_step_hint = Self::transient_source_step_hint(netlist, hinted_max_step);
        let mut source_basis = state_capture
            .and_then(state_capture::TransientStateCapture::source_basis)
            .unwrap_or(crate::circuit::SourceTimeBasis {
                tstep: source_step_hint,
                tstop,
            });
        if let Some(checkpoint) = resume {
            source_basis = checkpoint
                .source_time_basis_for_resume(&circuit, source_basis, self.config.spice_dialect)
                .map_err(SimulationError::Circuit)?;
        }
        source_basis.validate().map_err(SimulationError::Circuit)?;
        // A segment's sources keep the context of the run its image came from.
        if image.is_none() {
            circuit.set_independent_source_context(
                source_basis,
                self.source_rules(netlist),
                self.config.resource_limits,
            );
            circuit.set_xspice_transient_context(source_basis.tstep, source_basis.tstop);
        }
        circuit.set_xspice_segment_from_image(image.is_some());

        // `.TRAN ... UIC` skips the operating point: integration starts
        // from zero everywhere except user-supplied .IC node voltages
        // (applied below) and per-element IC= values (applied after the
        // reactive-history seeding), matching ngspice's MODEUIC semantics.
        let uic_requested = startup_mode.is_uic();

        // The origin is the first accepted model point, including UIC's
        // authored initial state. Positive timesteps must not replay it.
        #[cfg(feature = "veriloga")]
        if !resumed {
            circuit
                .prepare_veriloga_timepoint(
                    0.0,
                    0.0,
                    &CompanionCoefficients::backward_euler(),
                    true,
                    false,
                )
                .map_err(SimulationError::Circuit)?;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if !resumed {
            circuit
                .generated_veriloga_devices_mut()
                .set_analysis_step(true, false);
        }

        // Get the startup state. Ordinary transient validates the exact t=0
        // accepted equation contract below; its waveform can intentionally
        // differ from the source's separate DC value. UIC skips an operating
        // point altogether. Resume uses its accepted solution and original
        // recovery policy without evaluating startup equations again.
        let (mut solution, initial_solution_mode, mut accepted_transient_op) =
            if let Some(checkpoint) = resume {
                if checkpoint.solution.len() != circuit.matrix_size() {
                    return Err(SimulationError::Circuit(format!(
                        "checkpoint solution has {} unknowns, circuit has {}; \
                     the checkpoint belongs to a different elaboration",
                        checkpoint.solution.len(),
                        circuit.matrix_size()
                    )));
                }
                (
                    checkpoint.solution.clone(),
                    checkpoint.initial_solution_mode(),
                    None,
                )
            } else if let Some(image) = image {
                if image.solution.len() != circuit.matrix_size() {
                    return Err(SimulationError::Circuit(format!(
                        "segment image solution has {} unknowns, circuit has {}",
                        image.solution.len(),
                        circuit.matrix_size()
                    )));
                }
                (
                    image.solution.clone(),
                    startup::InitialSolutionMode::TransientOperatingPoint,
                    None,
                )
            } else if let Some(seed) = dc_seed {
                // Keep every supplied node and branch coordinate, including
                // the reactive state. TAHB must not silently select another OP.
                // A seed holds no line's port currents: they are solved from
                // it, on the lines' pairs, and only they are taken.
                let mut solution = seed.solution().to_vec();
                if dc_line_pairs.is_some() {
                    let mut guess = solution.clone();
                    guess.resize(circuit.matrix_size(), 0.0);
                    let solved = self.solve_nonlinear_with_guess_and_abort(
                        &mut circuit,
                        &mut matrix,
                        Some(&guess),
                        abort,
                    )?;
                    solution.extend_from_slice(&solved[solution.len()..]);
                }
                self.ensure_solved_dc_paths_to_ground(&mut circuit, &mut matrix, &solution)?;
                (
                    solution,
                    startup::InitialSolutionMode::DcOperatingPoint,
                    None,
                )
            } else if uic_requested {
                log::info!("Transient UIC startup: skipping the operating point");
                (
                    vec![0.0; circuit.matrix_size()],
                    startup::InitialSolutionMode::LinearizedSeed,
                    None,
                )
            } else if circuit.matrix_size() == 0 {
                (
                    Vec::new(),
                    startup::InitialSolutionMode::TransientOperatingPoint,
                    None,
                )
            } else {
                abort.observe_phase(crate::abort_signal::EnginePhase::OperatingPoint);
                let operating_point_timer = self.operating_point_timer();
                let initial = self.solve_transient_initial_solution(
                    netlist,
                    &mut circuit,
                    &mut matrix,
                    abort,
                );
                self.record_operating_point_time(operating_point_timer);
                // A startup with no coupled t = 0 fixed point is refused as
                // the operating point is; any other failure keeps the context
                // the boundary adds to it.
                #[cfg(feature = "veriloga")]
                let initial = initial.map_err(|error| {
                    let error = circuit.refuse_coupled_loop_without_fixed_point(
                        error,
                        crate::identity::AnalysisKind::Tran,
                        &matrix,
                    );
                    circuit.annotate_mixed_convergence_failure(error, 0.0, false)
                });
                let (mut solution, mode, contract) = initial?;
                let held_rows = Self::initial_condition_rows(
                    &self.collect_initial_condition_hints(netlist, &circuit),
                );
                self.settle_transient_charge(
                    &mut circuit,
                    &mut matrix,
                    &mut solution,
                    &held_rows,
                    contract,
                    abort,
                )?;
                (solution, mode, contract)
            };
        let mut origin_model_finish = None;
        if !resumed && !uic_requested && circuit.has_any_veriloga_devices() {
            Self::evaluate_analog_candidate(&mut circuit, &mut matrix, &solution)?;
            origin_model_finish = Self::inspect_transient_model_candidate(
                abort,
                &mut circuit,
                0.0,
                0.0,
                &solution,
                XspiceCompanionPolicy {
                    coefficients: &CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
                0.0,
                true,
                false,
                None,
            )?
            .finish;
            if origin_model_finish.is_some() {
                #[cfg(feature = "veriloga")]
                circuit
                    .prepare_veriloga_timepoint(
                        0.0,
                        0.0,
                        &CompanionCoefficients::backward_euler(),
                        true,
                        true,
                    )
                    .map_err(SimulationError::Circuit)?;
                #[cfg(feature = "veriloga-builtins-base")]
                circuit
                    .generated_veriloga_devices_mut()
                    .set_analysis_step(true, true);
                if !solution.is_empty() {
                    let constraints = self.collect_initial_condition_hints(netlist, &circuit);
                    let finalized = self.solve_nonlinear_transient_op_with_node_hints_and_abort(
                        &mut circuit,
                        &mut matrix,
                        0.0,
                        &Default::default(),
                        &constraints,
                        abort,
                    )?;
                    solution = finalized.values;
                    accepted_transient_op = finalized.accepted_contract;
                    self.settle_transient_charge(
                        &mut circuit,
                        &mut matrix,
                        &mut solution,
                        &Self::initial_condition_rows(&constraints),
                        accepted_transient_op,
                        abort,
                    )?;
                }
            }
        }
        if let Some(contract) = accepted_transient_op {
            self.ensure_solved_transient_operating_point_paths_to_ground(
                &mut circuit,
                &mut matrix,
                &solution,
                0.0,
                contract,
            )?;
        }
        if let Some(message) = circuit.take_xspice_evaluation_error() {
            return Err(SimulationError::Circuit(format!(
                "Code-model evaluation failed: {message}"
            )));
        }

        // Independent XSPICE models do not pass through the coupled HDL
        // acceptance barrier at t=0. Promote the solved bias once for models
        // whose first step reads it (e.g. the DAC latch and settling ramp).
        if !resumed
            && !uic_requested
            && initial_solution_mode != startup::InitialSolutionMode::LinearizedSeed
            && circuit.has_independent_xspice_evaluation()
        {
            for instance in &mut circuit.xspice_instances {
                if instance.needs_bias_acceptance() {
                    instance.make_mut().accept_timestep();
                }
            }
        }

        // Resume primes derived device caches from the accepted solution;
        // complete checkpoint histories are injected below after setup.
        let resume_time = resume.map_or_else(
            || image.map_or(0.0, |image| image.time),
            |checkpoint| checkpoint.time,
        );
        let numerical = self.config.resolved_transient_numerical_policy();
        let source_rules = circuit.independent_source_rules(self.config.spice_dialect);
        if source_rules.dialect == SpiceDialect::Xyce {
            // A resumed source must observe the tolerance belonging to the
            // restored accepted state before branch-current capture or any
            // other source evaluation occurs.
            let breakpoint_tolerance = 2.0 * xyce_hard_min_timestep(resume_time);
            circuit
                .voltage_sources
                .set_xyce_breakpoint_tolerance(breakpoint_tolerance);
            circuit
                .current_sources
                .set_xyce_breakpoint_tolerance(breakpoint_tolerance);
        }
        // .IC overrides describe the t=0 state; a resumed run is already
        // mid-trajectory, so they must not re-apply. Only UIC sets that state
        // by assignment: it skips the operating point, so this write is the
        // only thing that seeds the named nodes. An ordinary startup has
        // already solved them as clamps, and reasserting the authored value
        // there would overwrite the node an ideal source legitimately
        // outvoted -- ngspice reports the source's voltage on such a node.
        let applied_ic = if !resumed && uic_requested {
            self.apply_uic_voltages(netlist, &circuit, &mut solution)?
        } else {
            0
        };
        // UIC: per-element IC= values shape the t=0 state itself. Writing
        // them into the solution here means the recorded first point, the
        // device priming below, and the reactive-history seeding all see
        // one consistent state (ngspice holds UIC capacitors at their IC
        // value at the first instant).
        if !resumed && uic_requested {
            let num_nodes = circuit.num_nodes();
            for (ind_idx, ic) in circuit.inductors.ic.iter().enumerate() {
                let Some(ic) = ic else {
                    continue;
                };
                let branch = circuit.inductors.branch_indices[ind_idx];
                if branch == 0 {
                    continue;
                }
                if let Some(slot) = solution.get_mut(num_nodes + branch - 1) {
                    *slot = *ic;
                }
            }
        }
        if !resumed && uic_requested && circuit.has_any_veriloga_devices() {
            Self::evaluate_analog_candidate(&mut circuit, &mut matrix, &solution)?;
            origin_model_finish = Self::inspect_transient_model_candidate(
                abort,
                &mut circuit,
                0.0,
                0.0,
                &solution,
                XspiceCompanionPolicy {
                    coefficients: &CompanionCoefficients::backward_euler(),
                    xyce_one_step_order2: false,
                },
                0.0,
                true,
                false,
                None,
            )?
            .finish;
            if origin_model_finish.is_some() {
                #[cfg(feature = "veriloga")]
                circuit
                    .prepare_veriloga_timepoint(
                        0.0,
                        0.0,
                        &CompanionCoefficients::backward_euler(),
                        true,
                        true,
                    )
                    .map_err(SimulationError::Circuit)?;
                #[cfg(feature = "veriloga-builtins-base")]
                circuit
                    .generated_veriloga_devices_mut()
                    .set_analysis_step(true, true);
            }
        }
        // UIC skips the analog operating point, but it does not skip the
        // event-driven side's initialization. ngspice loads every device once
        // at TIME==0 even under MODEUIC, which is where a code model reads its
        // own initial-state parameters: `d_dff`'s `ic`, `d_fdiv`'s `i_count`,
        // a gate's settled output. Without this pass those branches never run,
        // so a flip-flop asked to start UNKNOWN starts LOW instead, and every
        // bridge treats the settled digital state as a transition it has to
        // ramp into from its own initial value.
        //
        // It runs after the `.IC`/element-IC writes above so bridges see the
        // same analog node voltages the first accepted point reports.
        if !resumed && uic_requested && circuit.has_independent_xspice_evaluation() {
            circuit.evaluate_xspice_with_analysis(
                0.0,
                0.0,
                &solution,
                crate::xspice::AnalysisType::Transient,
            );
            if let Some(message) = circuit.take_xspice_evaluation_error() {
                return Err(SimulationError::Circuit(format!(
                    "Code-model evaluation failed: {message}"
                )));
            }
        }

        // Xyce's implicit transient policy uses the classic diode's native
        // `origFlag` status (limiter activity only) for ENFORCEDEVICECONV.
        // Keep the DC/startup solve strict, and preserve strict behavior when
        // the deck or caller explicitly supplies ENFORCEDEVICECONV.
        let native_xyce_transient_convergence = numerical.nonlinear == NonlinearPolicy::Xyce
            && self.config.transient_enforce_device_convergence.is_none();
        circuit
            .diodes
            .set_native_xyce_transient_convergence(native_xyce_transient_convergence);
        circuit
            .mosfets
            .set_native_xyce_transient_convergence(native_xyce_transient_convergence);
        // The transient DAE carries no nodal floor. Xyce applies its GMIN
        // continuation only while solving the DC operating point, and ngspice
        // integrates at CKTdiagGmin = CKTgshunt, zero unless the deck sets
        // RSHUNT: a 1e12/1e12 Ohm divider reads 0.5 V at every point of its
        // transient. A floor changes even an ideal resistor's KCL by a
        // low-bit amount and pulls every node only leakage holds. Outside the
        // Xyce nonlinear policy each node the ground-path walk proves has no DC path
        // takes GMIN alone instead, as the operating point holds it, whether
        // this run solved that operating point, skipped it (UIC) or resumed
        // past it: a node only a current reaches, with no capacitor either,
        // has no equation without it. Pure event rows are pinned by the
        // assembly itself.
        if numerical.nonlinear != NonlinearPolicy::Xyce {
            Self::hold_every_node_without_dc_path(&mut circuit);
        }
        // A compact model's unconnected nodes take GMIN as the operating
        // point settles them, whether this run solved that operating point
        // or started without one.
        self.settle_compact_model_nodes_from_state(&mut circuit, &mut matrix, &solution)?;
        if let Some(pairs) = dc_line_pairs {
            circuit.release_dc_line_branches(pairs, &mut solution);
            matrix = self.build_matrix(&circuit)?;
            circuit.link_indices(&matrix);
            if self.phase_timings().is_some() {
                matrix.enable_phase_timing();
            }
        }
        let transient_baseline_diag_gmin = 0.0;
        if circuit.has_nonlinear_devices() {
            self.update_transient_nonlinear_devices(&mut circuit, matrix.team(), &solution)?;
        }
        circuit.refresh_jiles_atherton_inductances(&solution);

        let num_nodes = circuit.num_nodes();
        let size = circuit.matrix_size();
        let legacy_ngspice_bjt_only_nonlinearity = !circuit.bjts.is_empty()
            && circuit
                .bjts
                .devices
                .iter()
                .all(crate::device::Bjt::uses_legacy_gummel_poon)
            && circuit.diodes.is_empty()
            && circuit.mosfets.is_empty()
            && circuit.jfets.is_empty()
            && circuit.vswitches.is_empty()
            && circuit.iswitches.is_empty()
            && circuit.generic_switches.is_empty()
            && circuit.xyce_memristors.is_empty()
            && !circuit.has_xspice_devices()
            && {
                #[cfg(feature = "veriloga")]
                {
                    !circuit.has_veriloga_devices()
                }
                #[cfg(not(feature = "veriloga"))]
                {
                    true
                }
            };
        // Xyce's DampedNewton path delegates globalization to each device's
        // native limiter.  A global nodal trust region changes the accepted
        // Newton orbit after a retry (and is not part of Xyce's transient
        // algorithm), so keep this recovery guard on the ngspice/native path.
        let requires_conservative_nonlinear_limiting = numerical.nonlinear != NonlinearPolicy::Xyce
            && circuit.has_physical_nonlinear_devices();
        let nonlinear_source_ramp_cap_enabled = numerical.nonlinear != NonlinearPolicy::Xyce
            && Self::should_enable_nonlinear_source_ramp_cap(
                &circuit,
                requires_conservative_nonlinear_limiting,
            );
        let source_ramp_tracking_delta = Self::source_ramp_tracking_delta(
            &circuit,
            self.config.transient_node_activity_bound,
            numerical.timestep,
        );
        let enforce_device_convergence = self.transient_enforce_device_convergence();
        let has_shared_xyce_core_level2 = circuit.has_xyce_core_shared_level2();
        let uses_xyce_damped_solver =
            Self::uses_xyce_damped_transient_solver(&self.config, &circuit);
        // The direct physical DAE loader is narrower than the DampedNewton
        // solver itself.  Keep it behind the Xyce nonlinear policy and solver
        // gates so NOX/rescue paths never mix matrix-reconstructed and direct
        // residual contracts.
        let uses_direct_xyce_dae = numerical.nonlinear == NonlinearPolicy::Xyce
            && uses_xyce_damped_solver
            && circuit.supports_direct_xyce_level2_core_dae();
        // MutIndNonLin's hidden M/R equations are part of the physical DAE,
        // not an optional convergence hint.  A failed constitutive trial must
        // reject the Newton candidate even when Xyce's general device
        // convergence status test is disabled.
        let core_trial_converged = |circuit: &crate::circuit::CircuitData| {
            !circuit.has_xyce_core_inductors()
                || (!circuit.xyce_core_trial_invalid()
                    // MutIndNonLin2's forward-Euler magnetization limiter is
                    // reported through the device's native `origFlag`.  Xyce
                    // consults that flag when ENFORCEDEVICECONV is enabled;
                    // its runtime transient default is enabled even though
                    // the option metadata advertises zero.  The resolved
                    // policy therefore governs both the hidden LEVEL=1 rows
                    // and MutIndNonLin2's limiter here.
                    && (!enforce_device_convergence
                        || !circuit.has_xyce_core_level2()
                        || circuit.xyce_core_level2_trial_converged())
                    && (!enforce_device_convergence || circuit.xyce_core_trial_converged()))
        };
        let enforce_force_candidate_safety =
            requires_conservative_nonlinear_limiting || circuit.has_xspice_devices();
        let is_strictly_linear_transient = (!circuit.has_nonlinear_devices()
            && !circuit.has_xyce_core_inductors())
            || circuit.has_only_memoryless_linear_xspice_nonlinearity();
        let uses_inductor_correction = !circuit.inductors.is_empty()
            || !circuit.coupled_inductor_pairs.is_empty()
            || !circuit.multi_winding_transformers.is_empty();
        let uses_inductor_correction = uses_inductor_correction
            && (!circuit.has_only_xyce_core_inductors() || has_shared_xyce_core_level2);
        let uses_inductor_correction = uses_inductor_correction || uses_direct_xyce_dae;
        // ngspice's flat transient Newton: when junction devices replace
        // their own iterate voltages (legacy GP pnjlim in update), the full
        // node step is the algorithm; per-iteration node-delta clamps walk
        // the junction against frozen nodes and livelock turn-on edges.
        let junction_owns_steps = Self::junction_limiting_owns_newton_steps(&circuit);
        let prefer_dense_solver = Self::should_prefer_dense_transient_solver(
            is_strictly_linear_transient,
            size,
            circuit.has_xspice_devices(),
        );

        // Initialize timestep controller. BJT-heavy decks need a smaller
        // startup timestep to capture fast bias settling before transitioning
        // to larger steps.
        let has_bjts = !circuit.bjts.devices.is_empty();
        // An emptying diode can have almost no stored charge while the
        // line still drives a large alternating terminal voltage. Keep the
        // voltage predictor for recovery. A purely resistive clamp has no
        // such history and must be allowed to follow a sharp line arrival.
        // This is a topology property, so scan the devices once per run.
        let keep_voltage_estimator = Self::mixed_crossings_hold_node_voltage_estimator(&circuit)
            || (!circuit.tlines.is_empty()
                && circuit
                    .diodes
                    .devices
                    .iter()
                    .any(|d| d.has_charge_storage()));
        let (_startup_div, min_div) = Self::startup_timestep_divisors(has_bjts);
        let tran_step_hint = netlist.analyses.iter().find_map(|analysis| match analysis {
            AnalysisCommand::Tran { step, .. } if step.is_finite() && *step > 0.0 => Some(*step),
            _ => None,
        });
        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Tran)?;
        if netlist.options.transient_noise.is_some() {
            Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::TranNoise)?;
        }
        // Transient device noise is installed after the run's initial
        // operating point, so that point is the deterministic one and every
        // injected density is evaluated from a converged bias.
        let mut transient_noise = match netlist.options.transient_noise {
            None => None,
            Some(config) => {
                let bias = resume
                    .map(|checkpoint| {
                        crate::circuit::device_noise::TransientDeviceNoise::checkpoint_bias(
                            &checkpoint.transient_noise_words,
                            solution.len(),
                        )
                    })
                    .transpose()
                    .map_err(SimulationError::Circuit)?;
                let install = |circuit: &mut crate::CircuitData, point| {
                    self.install_transient_device_noise(
                        circuit,
                        bias.as_deref().unwrap_or(&solution),
                        point,
                        config,
                        tstop,
                        netlist.options.seed,
                        abort,
                    )
                };
                let runtime = match resume {
                    #[cfg(feature = "veriloga")]
                    Some(checkpoint) => checkpoint
                        .with_veriloga_states(&mut circuit, |circuit| {
                            install(circuit, device_noise::processes::NoisePoint::Accepted)
                        })
                        .map_err(SimulationError::Circuit)?,
                    _ => install(&mut circuit, device_noise::processes::NoisePoint::Settled),
                }?;
                if let Some(checkpoint) = resume {
                    circuit
                        .transient_device_noise_mut()
                        .expect("noise plan installed")
                        .restore_words(
                            &checkpoint.transient_noise_words,
                            checkpoint.time,
                            self.config.convergence_config.voltage_reltol,
                        )
                        .map_err(Self::transient_noise_checkpoint_refusal)?;
                }
                log::info!(
                    "Transient noise: {} device noise source(s) injected from seed {} \
                     at NOISEFMAX={:e} Hz (NT={:e} s), NOISESCALE={}",
                    runtime.source_count(),
                    runtime.seed(),
                    config.fmax,
                    1.0 / (2.0 * config.fmax),
                    config.scale,
                );
                Some(runtime)
            }
        };
        let mut breakpoints = if numerical.timestep == TimestepPolicy::Xyce {
            BreakpointManager::new_with_tolerance_and_policy(
                crate::numerics::integration::XYCE_BREAKPOINT_TOLERANCE,
                BreakpointStepPolicy::Xyce,
            )
        } else {
            BreakpointManager::new_with_tolerance(Self::ngspice_breakpoint_tolerance(
                hinted_max_step,
            ))
        };
        if numerical.timestep != TimestepPolicy::Xyce
            && Self::requires_conservative_ngspice_breakpoint_restart(&circuit, numerical.timestep)
        {
            // Native B3SOI and coupled-line histories, and HFET and delay-line
            // ones outside the ngspice timestep policy, still need the established
            // smaller warmup step to preserve transient accuracy. Keep this
            // capability guard independent of deck identity and let ordinary
            // ngspice-style circuits use the source-compatible scale.
            breakpoints.use_conservative_restart_step();
        }
        let source_window = BreakpointWindow {
            tstop,
            tstep_hint: source_step_hint,
            timestep: numerical.timestep,
            rules: source_rules,
        };
        let mut checkpoint_stop =
            state_capture.and_then(state_capture::TransientStateCapture::checkpoint_stop);
        Self::collect_transient_source_breakpoints(
            &circuit,
            source_window,
            &mut breakpoints,
            abort,
            self.config.resource_limits.max_result_values,
            checkpoint_stop.as_mut(),
        )?;
        // The sources' own corners, apart from every other stop the run makes
        // (the stop time, user and capture times, model events): an
        // `absdelay` carries each to a time point one delay later, and no
        // other stop is a corner of anything it reads.
        let veriloga_source_corners = if circuit.veriloga_has_delays() {
            circuit.plan_veriloga_delay_inputs(tstop, breakpoints.merge_tolerance());
            Some(breakpoints.permanent_snapshot())
        } else {
            None
        };
        let at_source_corner = |time: Value| {
            veriloga_source_corners
                .as_ref()
                .is_some_and(|corners| corners.at_breakpoint(time))
        };
        // ngspice's MODEUIC schedules a breakpoint at the first TSTEP
        // even when no source changes there (dctran.c). Reconstruct it
        // when replaying a table of accepted times without saved orders.
        // Recorded step sequences and continuations carry their own history.
        let ngspice_uic_step = tran_step_hint.filter(|_| {
            numerical.timestep == TimestepPolicy::Ngspice
                && uic_requested
                && !resumed
                && self.config.locked_time_grid.is_some()
                && self.config.locked_time_step_sizes.is_none()
        });
        if let Some(step) = ngspice_uic_step {
            Self::add_breakpoint_if_in_range(&mut breakpoints, step, tstop);
        }
        Self::add_breakpoint_if_in_range(&mut breakpoints, tstop, tstop);
        Self::add_user_transient_breakpoints(
            &mut breakpoints,
            netlist,
            tstop,
            abort,
            self.config.resource_limits.max_result_values,
        )?;
        Self::add_transient_noise_breakpoints(
            &mut breakpoints,
            &circuit,
            tstop,
            self.config.resource_limits.max_result_values,
        )?;
        #[cfg(feature = "veriloga")]
        if let Some(runtime) = transient_noise.as_mut() {
            runtime.schedule_history_clocks(&mut breakpoints, &circuit, 0, 0.0, tstop)?;
        }
        // A live state capture changes the solver grid by design. For a
        // checkpoint interruption first let the controller propose its own
        // step, including any earlier source, device or transport landing.
        if let Some(capture) = state_capture
            && checkpoint_stop.is_none()
        {
            for &time in capture.times() {
                Self::add_breakpoint_if_in_range(&mut breakpoints, time, tstop);
            }
        }
        Self::add_breakpoint_if_in_range(&mut breakpoints, tstop, tstop);
        let mut pending_dynamic_tline_breakpoints = resume
            .map(|checkpoint| checkpoint.pending_tline_arrivals().to_vec())
            .unwrap_or_default();
        if let Some(checkpoint) = resume {
            for &arrival in checkpoint.pending_tline_arrivals() {
                if arrival <= tstop {
                    breakpoints.add(arrival);
                }
            }
        }
        breakpoints.discard_through(resume_time);
        // A mixed module's discrete half starts running when its host is built,
        // so its first activation is already scheduled before the first step is
        // taken. Seeding it here is what keeps the first step from being the
        // one step that may sail past a digital event; every step after it is
        // clamped by the collection at the accepted point. Gated on a mixed
        // module being present so that a deck with only XSPICE devices takes
        // exactly the path it always took.
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            Self::collect_xspice_runtime_breakpoints(
                &mut circuit,
                &mut breakpoints,
                resume_time,
                (tstop, max_step),
                !resumed,
            )?;
        }
        // A checkpoint taken on a zero-duration edge holds the completion the
        // edge's model asked for there, and every checkpoint the other
        // breakpoints its models asked for; no model is evaluated at this
        // first point to ask again.
        let restore_model_schedule =
            |breakpoints: &mut BreakpointManager, checkpoint: &TransientCheckpoint| {
                breakpoints.restore_edge_completion_schedule(checkpoint.edge_completions(), tstop);
                breakpoints.restore_model_requests(checkpoint.requested_breakpoints(), tstop);
                breakpoints.restore_model_landings(checkpoint.requested_landings(), tstop);
            };
        if let Some(checkpoint) = resume {
            restore_model_schedule(&mut breakpoints, checkpoint);
        }
        let configured_initial_step = self
            .config
            .transient_initial_timestep
            .filter(|step| step.is_finite() && *step > 0.0);
        let fresh_initial_step = if numerical.timestep == TimestepPolicy::Xyce {
            Self::xyce_initial_timestep(
                resume_time,
                tstop,
                configured_initial_step.or(tran_step_hint),
                hinted_max_step,
                breakpoints.next_after(resume_time),
            )
        } else {
            // A resume without a continuation restarts at its checkpoint as a
            // run starts at t = 0, sitting on a breakpoint: the cap is the gap
            // to the next breakpoint, not that breakpoint's absolute time.
            configured_initial_step
                .map(|step| step.max(Value::MIN_POSITIVE))
                .unwrap_or_else(|| {
                    Self::ngspice_initial_timestep_from(
                        resume_time,
                        breakpoints.next_after(resume_time),
                        tstop,
                        tran_step_hint,
                        hinted_max_step,
                    )
                })
        };
        let initial_step = resume_continuation
            .map(|continuation| continuation.next_step)
            .unwrap_or(fresh_initial_step);
        let practical_min = Self::startup_practical_min_timestep(
            has_bjts,
            hinted_max_step,
            min_div,
            tran_step_hint,
        );
        let preferred_min_dt = practical_min.max(self.config.min_timestep.max(1e-15));
        let model_min_dt = circuit.veriloga_integration_timestep_floor();
        let mut policy_min_dt = if numerical.timestep == TimestepPolicy::Xyce {
            xyce_hard_min_timestep(resume_time)
        } else {
            Self::ngspice_hard_min_timestep(hinted_max_step, preferred_min_dt)
        };
        let hard_min_dt = hard_min_at_clock(policy_min_dt, model_min_dt, resume_time);
        // The floor the stepper will have at the stop time, which is the one
        // that decides whether a breakpoint just before it is another instant.
        let stop_floor = hard_min_at_clock(
            if numerical.timestep == TimestepPolicy::Xyce {
                xyce_hard_min_timestep(tstop)
            } else {
                policy_min_dt
            },
            model_min_dt,
            tstop,
        );
        breakpoints.reconcile_onto_stop(tstop, stop_floor);
        // A mixed module's discrete half schedules on its own declared
        // precision, which can be far finer than this. Tell it what the analog
        // side can resolve so an activation inside that window is landed
        // instead of reported as a breakpoint the stepper skipped. A code
        // model's window is built from the same floor. The breakpoint
        // schedule takes a breakpoint less than one floor ahead of a time as
        // reached there, and one further ahead as a step target.
        circuit.set_analog_step_floor(hard_min_dt);
        breakpoints.set_step_floor(hard_min_dt);
        circuit.set_absdelta_expression_tolerance(self.voltage_abstol());
        circuit.set_foreign_event_tick(self.config.hdl.foreign_event_tick);
        publish_code_model_coincidence(&mut circuit, &breakpoints);
        let mut xyce_breakpoint_span_ceiling = XyceBreakpointSpanCeiling::new(
            self.config
                .effective_transient_min_steps_between_breakpoints(),
        );
        let startup_span_ceiling = if let Some(continuation) = resume_continuation {
            xyce_breakpoint_span_ceiling
                .restore_active_ceiling(continuation.breakpoint_span_ceiling)
                .map_err(SimulationError::Circuit)?
        } else {
            xyce_breakpoint_span_ceiling.anchor(
                resume_time,
                breakpoints.next_after(resume_time),
                tstop,
            )
        };
        let device_steps = DeviceStepLimits::new(self, &circuit);
        let startup_raw_max_dt = if numerical.timestep == TimestepPolicy::Xyce {
            device_steps
                .limit(&circuit, resume_time, hinted_max_step)
                .min(startup_span_ceiling.unwrap_or(Value::INFINITY))
        } else {
            configured_initial_step
                .map(|step| hinted_max_step.max(step))
                .unwrap_or(hinted_max_step)
        };
        // Restore the producing controller's effective maximum before applying
        // this resumed segment's raw device/span cap. Runtime `set_max_dt`
        // raises a raw cap below the already-established hard floor; reversing
        // that ordering would instead lower the floor at an arbitrary seam.
        // Applying the current raw cap second also preserves Xyce's contract
        // that an extended restart may select its own per-run maximum step.
        let startup_controller_max_dt = resume_continuation
            .map(|continuation| continuation.controller_max_step)
            .unwrap_or(startup_raw_max_dt);
        let effective_max_dt = hinted_max_step.min(startup_controller_max_dt);
        if effective_max_dt < model_min_dt {
            return Err(SimulationError::Circuit(format!(
                "Verilog-A transient maximum timestep {effective_max_dt:e}s is below the supported integration minimum {model_min_dt:e}s"
            )));
        }
        let mut timestep = TimestepController::new_with_preferred_min(
            initial_step,
            hard_min_dt,
            preferred_min_dt,
            startup_controller_max_dt,
        );
        if resume_continuation.is_some() {
            timestep.set_max_dt(startup_raw_max_dt);
        }
        // Accepted generated timer state owns an exact absolute event target.
        // It is reconstructed from t=0/checkpoint state below and replaced
        // only after another atomic Verilog-A acceptance.
        let mut pending_veriloga_event_time: Option<Value> = None;
        // What the point at that target holds of the Verilog-A analog events
        // that own it; `None` where only discrete activations do.
        let mut pending_analog_model_event: Option<AnalogEventLanding> = None;
        // Whether a discrete activation is among the instants that target
        // serves: the fold reached it from one.
        let mut pending_landing_serves_activation = false;
        // The floor grid the current run of sub-minimum landings walks. It
        // belongs to the run rather than to any one point, which is what keeps
        // a march at the minimum from drifting off the grid it started on, and
        // a resumed run continues the march its checkpoint was taken inside.
        let mut veriloga_floor_grid = resume.map_or_else(
            FloorLandingGrid::default,
            TransientCheckpoint::floor_landing_grid,
        );
        #[cfg(feature = "veriloga")]
        let laplace_controls = truncation::LaplaceControl::collect(&circuit);
        let transient_lte_reltol = self.transient_lte_reltol();
        let transient_lte_abstol = self.transient_lte_abstol();
        // The explicit RBI current is an algebraic conditioning variable;
        // Xyce's BJT DAE eliminates it. Keep it in Newton and all histories,
        // but not in Xyce's error weights or WRMS vector dimension.
        let mut lte_auxiliary_indices = if numerical.timestep == TimestepPolicy::Xyce
            && self.config.transient_lte_reference != Some(TransientLteReference::PredictorLocal)
        {
            circuit
                .bjts
                .devices
                .iter()
                .filter_map(|device| {
                    device
                        .mna_rbi_branch_matrix_node(num_nodes)
                        .map(|node| node - 1)
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        lte_auxiliary_indices.sort_unstable();
        let mut lte_estimator = LteEstimator::with_tolerances_and_reference(
            transient_lte_reltol,
            transient_lte_abstol,
            self.config.resolved_transient_lte_reference(),
        )
        .with_auxiliary_indices(lte_auxiliary_indices, size)
        .map_err(SimulationError::Circuit)?;
        if lte_estimator.uses_accepted_solution_reference() {
            lte_estimator.seed_initial_solution(&solution[..size.min(solution.len())]);
        }
        if let Some(checkpoint) = resume {
            checkpoint
                .restore_lte_references(&mut lte_estimator)
                .map_err(SimulationError::Circuit)?;
        } else if image.is_some() {
            // The run an image came from restarted its predictor at the
            // image's time, a hard breakpoint; the segment's history starts
            // there too.
            lte_estimator.restart_history_from(&solution);
        }

        // Floor-dt livelock detection: dozens of consecutive accepted points
        // at the hard-minimum timestep can mean the controller is trapped —
        // forced accepts feed the truncation estimators garbage history,
        // which pins the next dt right back at the floor (observed on
        // diode-bridge dead-zone crossings, where the cap-companion/bleeder
        // conductance ratio also exceeds f64 conditioning below ~1e-13 s).
        // The streak triggers a breakpoint-style integration restart;
        // re-triggering shortly after fails the run instead of spinning.
        const LIVELOCK_STREAK_RESTART: usize = 32;
        // Deliberately not carried across a checkpoint resume: a resumed
        // segment restarts the count at zero, which can only delay the
        // sub-minimum refusal, never cause one.
        let mut sub_minimum_activation_streak = 0_usize;
        let livelock_dt_ceiling = (timestep.hard_min_dt() * 64.0).max(1e-22);
        // Two restarts at the same wall mean the restart cannot escape it;
        // a wall further along the time axis gets its own fresh attempt.
        let livelock_restart_spacing = (tstop * 1e-6).max(timestep.hard_min_dt() * 1e4);
        let mut livelock_streak = 0_usize;
        let mut livelock_last_restart_t: Option<Value> = None;
        let mut lte_warmup_skips = 0_u8;
        let mut accepted_interval_count = 0_usize;
        // Xyce's global first-step phase and its first interval after a
        // breakpoint are separate controller states. A resumed result segment
        // always starts with one stored point, so its local length cannot
        // reconstruct either state.
        let mut analysis_first_step_pending = resume_continuation.map_or_else(
            || !resumed || resume_time.to_bits() == 0.0_f64.to_bits(),
            |continuation| continuation.analysis_first_step_pending,
        );
        // Keep the Xyce restart phase inactive for native LTE: native
        // breakpoint departures still need accepted charge/timestep history
        // for truncation and order promotion, including after checkpoint resume.
        let mut xyce_lte_restart_first_step = resume_continuation.map_or_else(
            || {
                resumed
                    && resume_time.to_bits() != 0.0_f64.to_bits()
                    && lte_estimator.uses_accepted_solution_reference()
            },
            |continuation| continuation.xyce_breakpoint_restart_pending,
        );

        // Integration method selection:
        // - TrapGear => adaptive trap/gear switching, on explicit request
        // - Other modes => fixed method (honor SimulationConfig exactly)
        // Xyce's default integrator is OneStep (N_ANP_Transient.C:147), a
        // trapezoidal rule with its own order selection that never switches
        // to Gear on its own; Gear only runs when a deck selects METHOD=GEAR.
        // The oscillation-triggered Gear2 switch is RSpice's policy, so the
        // Xyce stepping runs even a requested TrapGear as plain trapezoidal.
        let fixed_method = match self.config.integration_method {
            IntegrationMethod::TrapGear if numerical.timestep == TimestepPolicy::Xyce => {
                Some(IntegrationMethod::Trapezoidal)
            }
            IntegrationMethod::TrapGear => None,
            method => Some(method),
        };
        let mut trapgear = TrapGearController::new();
        if let Some(method) = fixed_method {
            trapgear.force_method(method);
        } else if xyce_lte_restart_first_step {
            // Xyce reinitializes OneStep from the accepted breakpoint
            // solution. The hybrid detector is RSpice policy layered above
            // that integrator, so it must discard pre-discontinuity evidence
            // and use the same accepted solution as its derivative origin.
            trapgear.restart_from(&solution);
        }
        // Track integration method order for LTE scaling
        let effective_method_order = |method: IntegrationMethod, trap_order: u8| -> u32 {
            match method {
                IntegrationMethod::BackwardEuler => 1,
                IntegrationMethod::Trapezoidal
                | IntegrationMethod::TrapGear
                | IntegrationMethod::Gear2
                    if trap_order <= 1 =>
                {
                    1
                }
                _ => 2, // Trapezoidal and Gear2 are both order 2
            }
        };
        let current_integration_method = |tg: &TrapGearController| -> IntegrationMethod {
            fixed_method.unwrap_or_else(|| tg.current_method())
        };
        let native_predictor_local = !lte_estimator.uses_accepted_solution_reference();
        let xyce_iteration_error_control = numerical.timestep == TimestepPolicy::Xyce
            && self.config.transient_error_control == TransientErrorControl::NonlinearIterations;
        let xyce_min_order = self.config.transient_timeint_min_order;
        let xyce_max_order = self.config.transient_timeint_max_order;
        // The order of the first step of a run, of a resumed run and of a
        // restart, and of the retry of a step that did not converge. Every
        // method starts there: Gear's two-step formula would read a state
        // from before the start.
        let order_after_restart = xyce_startup_or_restart_order(xyce_min_order);

        // Stop is answered between the sections that shape the run's results,
        // not only in the step loop: on a large circuit each of them runs for
        // a noticeable time after the operating point, and the loop's first
        // check comes only after the last of them.
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        // Initialize result storage with actual MNA node names. Native Xyce
        // memristor resistance remains a typed store trace and never enters
        // this voltage namespace.
        let node_names = circuit.node_names_sorted();
        // Which of those names is an event-only net, and in which domain, by
        // the circuit's own classification. `node_names[i]` is node `i + 1`.
        let event_only_nodes: Vec<Option<EventOnlyNetKind>> = (1..=node_names.len())
            .map(|node| circuit.event_only_net_kind(node))
            .collect();
        // An authored `V()` of one is an assertion the run cannot honour, so
        // it is refused here rather than answered with the placeholder row's
        // zero — before the first timepoint is solved.
        Self::refuse_authored_event_only_voltages(
            netlist,
            &node_names,
            &event_only_nodes,
            OutputAnalysisKind::Tran,
        )?;

        log::debug!("Transient node mapping contains {} nodes", node_names.len());
        if log::log_enabled!(log::Level::Trace) {
            for (i, name) in node_names.iter().enumerate() {
                let dc_v = solution.get(i).copied().unwrap_or(0.0);
                log::trace!("Transient node[{i}] = '{name}', V_dc = {dc_v:.4}");
            }
        }
        if applied_ic > 0 {
            log::info!(
                "Applied {} .IC node override(s) to transient initial state",
                applied_ic
            );
        }
        if !resumed {
            // Xyce seeds both accepted store-vector history levels from the
            // operating-point trial before the first real transient timepoint.
            circuit.initialize_generic_switch_transient_history();
            circuit
                .initialize_xyce_team_resistance_noise(resume_time)
                .map_err(SimulationError::Circuit)?;
        }
        let mut store_traces = Vec::with_capacity(circuit.xyce_memristors.len());
        for binding in &mut circuit.xyce_memristors {
            if let Some(resistance) = Self::xyce_memristor_resistance_output(binding, &solution)? {
                binding.resistance_store = resistance;
            }
            store_traces.push(crate::engine::TransientStoreTrace {
                name: format!("{}:R", binding.name),
                values: vec![binding.resistance_store],
            });
        }

        let mut branch_names = circuit.branch_names_sorted();
        let derived_branch_currents =
            Self::derived_transient_branch_currents(netlist, &circuit, &branch_names);
        branch_names.extend(
            derived_branch_currents
                .iter()
                .map(|&branch| Self::derived_transient_branch_name(&circuit, branch)),
        );
        let retain_xyce_voltage_source_currents = self.config.spice_dialect == SpiceDialect::Xyce
            && netlist
                .output_requests
                .iter()
                .any(|request| request.requires_transient_device_current_operand());
        let has_xyce_complete_voltage_wildcard = netlist.params.expression_dialect()
            == crate::config::ExpressionDialect::Xyce
            && netlist
                .output_requests
                .iter()
                .any(crate::netlist::OutputRequest::has_complete_transient_voltage_wildcard);
        let has_complete_save_voltage_wildcard = netlist
            .output_requests
            .iter()
            .any(crate::netlist::OutputRequest::has_complete_transient_save_voltage_wildcard);
        let external_wildcard_nodes = if has_xyce_complete_voltage_wildcard
            || has_complete_save_voltage_wildcard
        {
            Some(
                crate::netlist::collect_output_node_namespace_with_limits_and_abort(
                    netlist,
                    self.config.resource_limits,
                    abort,
                )
                .map_err(|error| match error {
                    crate::netlist::ParseWithAbortError::Aborted => SimulationError::Aborted,
                    crate::netlist::ParseWithAbortError::Parse(error) => SimulationError::Netlist(
                        format!("V(*) external-node namespace could not be elaborated: {error}"),
                    ),
                })?
                .into_external(),
            )
        } else {
            None
        };
        // The digital buses this run declares over its own event nodes: one
        // per vector discrete port of a mixed Verilog-AMS module, which is the
        // only boundary in the engine that knows a set of deck nodes is one
        // word. Materialized here, once, because three things have to agree
        // about it inside one run — the retention plan below, the result the
        // run publishes, and the live sample hook — and one producer is what
        // keeps them from drifting apart.
        let mut digital_buses = mixed_module_bus_declarations(&circuit, &node_names)?;
        let code_model_buses = code_model_bus_declarations(&circuit, &node_names, &digital_buses);
        digital_buses.extend(code_model_buses);
        let converter_endpoints = circuit.mixed_converter_event_endpoints();
        let (esave_variables, esave_nets) = TransientCapturePlan::validate_esave_list(
            netlist,
            TransientNodeNamespace {
                names: &node_names,
                event_only: &event_only_nodes,
                converter_endpoints: &converter_endpoints,
            },
            &circuit.mixed_boundary_trace_nodes(),
            &digital_buses,
            |request| {
                #[cfg(feature = "veriloga")]
                {
                    let named =
                        |signals: Vec<(usize, String, crate::xspice::verilog::HdlVariable)>| {
                            signals
                                .into_iter()
                                .map(|signal| (signal.1.clone(), signal))
                                .collect::<Vec<_>>()
                        };
                    Ok(match request {
                        HdlSave::All { depth } => {
                            Some(named(circuit.every_hdl_signal(depth, false)))
                        }
                        HdlSave::Testbenches => Some(named(circuit.every_hdl_signal(None, true))),
                        HdlSave::Pattern { pattern, depth } => {
                            Some(named(circuit.hdl_signals_matching(pattern, depth)))
                        }
                        HdlSave::Name { name, depth } => {
                            circuit.resolve_hdl_save(name, depth)?.map(named)
                        }
                    })
                }
                #[cfg(not(feature = "veriloga"))]
                {
                    let _ = request;
                    Ok(None::<Vec<(String, std::convert::Infallible)>>)
                }
            },
        )?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut capture_plan = TransientCapturePlan::compile(
            netlist,
            TransientNodeNamespace {
                names: &node_names,
                event_only: &event_only_nodes,
                converter_endpoints: &converter_endpoints,
            },
            &branch_names,
            retain_xyce_voltage_source_currents.then_some(circuit.voltage_sources.names.as_slice()),
            external_wildcard_nodes.as_ref(),
            &digital_buses,
            esave_nets.as_ref(),
        );
        // A meter's label is its branch under another name: its samples are
        // kept only where the deck reads the current by that name, so a
        // blanket selection lists each terminal's current once, under the
        // meter's own name. A measurement reads an unkept label through the
        // meter's report of the same name.
        let first_derived = branch_names
            .len()
            .saturating_sub(derived_branch_currents.len());
        for (offset, branch) in derived_branch_currents.iter().enumerate() {
            if branch.kind != DerivedTransientBranchCurrentKind::VerilogATerminalLabel {
                continue;
            }
            let Some(name) = branch_names.get(first_derived + offset) else {
                continue;
            };
            let named = (!netlist.saves.keeps_everything()
                && netlist.saves.selects(&format!("I({name})")))
                || netlist
                    .output_requests
                    .iter()
                    .any(|request| request.selects_transient_device_current(name));
            if let Some(kept) = capture_plan.branch_currents.get_mut(first_derived + offset) {
                *kept = named;
            }
        }
        // Decide before the sink schema is fixed whether physical events
        // can have a finite outgoing current different from the row.
        let physical_options = charge_event::EventOptions {
            limits: self.config.resource_limits,
            solver: matrix.solver_options(),
            nodal_gmin: transient_baseline_diag_gmin,
            iterations: self.transient_newton_iteration_budget(false),
            backtracks: 32,
            voltage_tolerance: self.voltage_abstol(),
            current_tolerance: self.current_abstol(),
            charge_tolerance: self.charge_abstol(),
            relative_tolerance: self.voltage_reltol(),
            compiled: Default::default(),
        };
        let physical_flux_tolerance = self.config.transient_event_flux_abstol;
        let has_linear_events = charge_event::circuit::PreparedEventCircuit::has_linear_events(
            &circuit,
            physical_flux_tolerance,
            &physical_options,
            abort,
        )?;
        // The published side of a source jump, its measured outgoing limit,
        // and the checkpoint seam must all describe the same source values.
        // Keep them fixed when comparing integration algorithms.
        let incoming_source_limits = source_rules.dialect == SpiceDialect::BestAvailable;
        let mut current_limits = if has_linear_events
            || charge_event::circuit::PreparedEventCircuit::supports_scalar_line_events(&circuit)
            || (incoming_source_limits
                && !netlist.measurements.is_empty()
                && source_events::may_jump(&circuit, abort)?)
        {
            current_limits::plan(
                netlist,
                &node_names,
                &branch_names,
                &capture_plan,
                &mut store_traces,
            )
        } else {
            Vec::new()
        };
        // A declaration whose members this run does not record cannot be
        // answered: every route that carries a bus judges it against the
        // traces and refuses one whose member has none. Retention is
        // all-or-nothing per bus, so a bus is either wholly recorded or wholly
        // absent, and an absent one is dropped rather than published as a
        // claim nothing can honour.
        digital_buses.retain(|bus| capture_plan.records_whole_bus(bus, &node_names));
        let sample_buses = transient_sample_buses(&digital_buses, &node_names)
            .map_err(SimulationError::Circuit)?;
        let trace_capacity = self.transient_initial_trace_capacity(
            (tstop - resume_time).max(0.0),
            hinted_max_step,
            capture_plan
                .analog_values_per_sample()
                .saturating_add(store_traces.len())
                .saturating_add(1),
        );
        // A run writing to a result sink keeps its store traces and step sizes in the rows.
        if result_sink.is_none() {
            for trace in &mut store_traces {
                trace
                    .values
                    .reserve(trace_capacity.saturating_sub(trace.values.len()));
            }
        }
        if !resumed {
            circuit
                .behavioral_sources
                .accept_transient_step(&solution, resume_time)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        }
        let step_sizes = if result_sink.is_some() {
            Vec::new()
        } else {
            let mut step_sizes = Vec::with_capacity(trace_capacity);
            step_sizes.push(0.0);
            step_sizes
        };
        // A native-source checkpoint at an ordinary source jump has no
        // separate event image. The accepted solution itself is incoming.
        let seam_side = if resume.is_some()
            && resume_time > 0.0
            && self.config.locked_time_grid.is_none()
            && incoming_source_limits
            && current_limits::jumps(&circuit, resume_time)
        {
            SourceTimeSide::LeftLimit
        } else {
            SourceTimeSide::Published
        };
        let branch_currents = Self::initial_transient_branch_currents(
            &mut circuit,
            &solution,
            num_nodes,
            (resume_time, seam_side),
            uic_requested,
            &derived_branch_currents,
        )?;
        // The operating-point and UIC startup paths both need one explicit,
        // final t=0 Verilog-A pass against the solution that will actually be
        // reported. Commit it exactly once so sampled/event operators advance
        // their origin-time state before the first positive timestep.
        if !resumed && circuit.has_any_veriloga_devices() {
            let origin_state = circuit.nonlinear_state_snapshot();
            let origin_result = (|| -> Result<(), SimulationError> {
                Self::evaluate_analog_candidate(&mut circuit, &mut matrix, &solution)?;
                // The origin is where every waveform starts: a delayed copy
                // starts one delay later.
                circuit.set_veriloga_source_corner(0.0, true)?;
                if circuit.has_coupled_event_nets() {
                    self.accept_transient_models(
                        abort,
                        &mut circuit,
                        &mut matrix,
                        &mut solution,
                        0.0,
                        0.0,
                        &CompanionCoefficients::backward_euler(),
                        false,
                        false,
                        0.0,
                        true,
                        origin_model_finish.is_some(),
                        None,
                    )?;
                } else {
                    circuit.accept_model_transient_timestep(
                        0.0,
                        0.0,
                        &solution,
                        &CompanionCoefficients::backward_euler(),
                        true,
                        origin_model_finish.is_some(),
                    )?;
                }
                Self::collect_xspice_runtime_breakpoints(
                    &mut circuit,
                    &mut breakpoints,
                    resume_time,
                    (tstop, max_step),
                    true,
                )?;
                (
                    pending_veriloga_event_time,
                    pending_analog_model_event,
                    pending_landing_serves_activation,
                ) = accepted_veriloga_event_time(
                    &mut circuit,
                    &mut veriloga_floor_grid,
                    (resume_time, true),
                    timestep.hard_min_dt(),
                    (tstop, max_step),
                    breakpoints.next_after(resume_time),
                )?;
                if circuit.has_any_veriloga_devices()
                    && let Some(bound) = circuit
                        .veriloga_timestep_bound()
                        .map_err(SimulationError::Circuit)?
                        .map(|bound| {
                            reconciled_model_bound(
                                resume_time,
                                bound,
                                pending_veriloga_event_time,
                                timestep.hard_min_dt(),
                            )
                        })
                    && bound.max(timestep.hard_min_dt()) < timestep.dt()
                {
                    timestep.force_step(bound.max(timestep.hard_min_dt()).min(max_step));
                }
                Ok(())
            })();
            if let Err(error) = origin_result {
                circuit.restore_nonlinear_state(origin_state);
                return Err(error);
            }
        } else if !resumed && circuit.has_xspice_event_driven_devices() {
            // Independent clocks already ran at the operating point or UIC
            // origin. Publish their first requested toggles before either
            // checkpointing t=0 or choosing the first positive step.
            Self::collect_xspice_runtime_breakpoints(
                &mut circuit,
                &mut breakpoints,
                resume_time,
                (tstop, max_step),
                true,
            )?;
        }
        if !resumed {
            circuit
                .set_veriloga_analysis_phase(rspice_veriloga_runtime::AnalogAnalysisPhase::Point)
                .map_err(SimulationError::Circuit)?;
            Self::publish_pending_model_finish(abort, origin_model_finish.take())?;
            Self::deliver_accepted_analog_tasks(
                &mut circuit,
                abort,
                crate::ModelFinishPoint::Transient { time: 0.0 },
            )?;
        }
        let mut result = TransientResult {
            // Ground is not among `node_names`.
            instance_unknowns: circuit.instance_unknown_kinds().split_off(1),
            potential_units: circuit.potential_units().split_off(1),
            event_only_nodes: event_only_nodes.clone(),
            voltage_impulses: None,
            current_impulses: None,
            // The time and waveform columns are the rows the run writes to
            // its result sink; a run kept in memory moves them in at its end.
            time: Vec::new(),
            step_sizes,
            voltages: (0..num_nodes).map(|_| Vec::new()).collect(),
            branch_currents: (0..branch_currents.len()).map(|_| Vec::new()).collect(),
            num_nodes,
            node_names,
            branch_names,
            digital_traces: Vec::new(),
            digital_buses,
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces,
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let mut external_sink = result_sink.map(std::cell::RefCell::borrow_mut);
        // The device report at row 0, recorded once the row is written.
        let initial_device_ops = if record_device_op_traces {
            Some((
                SavedDeviceOps::keep(
                    saved_device_ops,
                    circuit
                        .initial_transient_device_op_report(&solution)
                        .map_err(SimulationError::Circuit)?,
                ),
                Self::veriloga_terminal_meter_observables(&circuit, &solution)?,
            ))
        } else {
            None
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut rows = {
            let layout = TransientRowLayout::new(
                &capture_plan.voltages,
                &capture_plan.branch_currents,
                num_nodes,
                branch_currents.len(),
            );
            match external_sink.as_deref_mut() {
                // An instance parameter cannot move during the run: a sink
                // keeps it as a constant column of every row. Each device
                // value the first report names is a column too; the result
                // keeps its trace's name, in the order a run in memory has.
                Some(sink) => {
                    let device_ops = initial_device_ops
                        .as_ref()
                        .map(|(report, observed)| {
                            result_rows::device_op_columns(
                                report,
                                observed,
                                circuit.veriloga_variable_reads(),
                            )
                        })
                        .unwrap_or_default();
                    result.device_op_traces = device_ops
                        .iter()
                        .map(|(device, parameter)| {
                            crate::analysis::transient::TransientDeviceOpTrace {
                                device_name: device.clone(),
                                parameter: parameter.clone(),
                                values: Vec::new(),
                            }
                        })
                        .collect();
                    // Each lead power its rows can sum is a column too, so
                    // nothing reads the rows back to sum it after the run. A
                    // run that records its device values in its result rather
                    // than its rows sums its powers after the run.
                    let powers = if initial_device_ops.is_some() && device_ops.is_empty() {
                        Vec::new()
                    } else {
                        lead_power::requested_lead_power(netlist)?
                    };
                    let layout = layout
                        .with_step_and_stores(
                            result
                                .store_traces
                                .iter()
                                .map(|trace| trace.name.clone())
                                .collect(),
                        )
                        .with_device_ops(device_ops)
                        .with_lead_powers(&powers, &result.node_names, &result.branch_names)
                        .with_constants(circuit.requested_static_instance_parameters(netlist));
                    result
                        .device_op_traces
                        .extend(layout.power_devices().map(|device| {
                            crate::analysis::transient::TransientDeviceOpTrace {
                                device_name: device.to_owned(),
                                parameter: "P".to_owned(),
                                values: Vec::new(),
                            }
                        }));
                    TransientRows::to_sink(layout, sink)
                }
                None => TransientRows::in_memory(layout, trace_capacity),
            }
        };
        {
            let schema = rows.layout().schema(
                &result.node_names,
                &result.potential_units,
                &result.instance_unknowns,
                &result.branch_names,
            );
            rows.begin(&schema)?;
            // Row 0: the operating point (or the UIC or checkpoint state) the
            // integration leaves from, with each branch's initial current.
            let (layout, row) = rows.gather();
            let saved_voltages = layout.voltage_nodes().len();
            for (value, &node) in row.iter_mut().zip(layout.voltage_nodes()) {
                *value = solution.get(node).copied().unwrap_or(0.0);
            }
            for (value, &branch) in row[saved_voltages..]
                .iter_mut()
                .zip(layout.current_branches())
            {
                *value = branch_currents[branch][0];
            }
            // Row 0's step is 0; its store traces hold the values they start from, which move
            // into the row.
            if let Some(first) = rows.layout().store_slots() {
                let (_, row) = rows.gather();
                for (slot, trace) in row[first..].iter_mut().zip(&mut result.store_traces) {
                    *slot = trace.values.first().copied().unwrap_or(0.0);
                    trace.values = Vec::new();
                }
            }
            rows.push(resume_time)?;
        }
        if let Some(waves) = wave_outputs.as_ref() {
            waves.borrow_mut().accept(
                (resume_time, seam_side),
                &mut circuit,
                &solution,
                num_nodes,
                None,
                &|circuit| circuit.initial_transient_device_op_report(&solution),
            )?;
        }
        drop(branch_currents);
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if let Some((report, observed)) = initial_device_ops {
            result_rows::record_first_device_ops(&mut result, &mut rows, report, &observed)?;
        }
        let mut event_changes = Vec::new();
        let mut event_trace_points = Vec::new();
        circuit.configure_event_traces(if record_xspice_event_traces {
            &capture_plan.event_nodes
        } else {
            &[]
        });
        // The HDL variables `.ESAVE` names, traced beside the nets. An
        // `.ESAVE` list is what names them, so a run with event tracing off
        // has none.
        #[cfg(feature = "veriloga")]
        let mut hdl_variables = hdl_variables::HdlVariableCapture::configure(
            &mut circuit,
            &esave_variables,
            &result.node_names,
            if record_xspice_event_traces {
                &capture_plan.event_nodes
            } else {
                &[]
            },
        )?;
        #[cfg(not(feature = "veriloga"))]
        let mut hdl_variables = {
            let _ = esave_variables;
            hdl_variables::HdlVariableCapture::default()
        };
        result
            .digital_buses
            .extend(hdl_variables.buses().iter().cloned());
        // A sink takes the event traces as they go, each its own signal.
        let mut sink_events = if rows.keeps_rows() {
            None
        } else {
            Some(sink_events::SinkEvents::declare_nets(
                &mut rows,
                &result.node_names,
                &result.event_only_nodes,
                if record_xspice_event_traces {
                    &capture_plan.event_nodes
                } else {
                    &[]
                },
                &hdl_variables.slot_kinds(),
            )?)
        };
        let mut digital_snapshot = Vec::new();
        let mut digital_event_codes = Vec::new();
        let mut real_snapshot = Vec::new();
        let mut digital_trace_indices = rustc_hash::FxHashMap::default();
        let mut real_trace_indices = rustc_hash::FxHashMap::default();
        let mut retained_result_values =
            Self::transient_result_value_count(&result).saturating_add(rows.unfilled_values());
        let mut t = resume_time;
        let force_accept_protected_nodes = circuit.force_accept_protected_nodes();
        let mut voltage_lte_excluded_nodes = circuit.transient_voltage_lte_excluded_nodes();
        let mut solution_lte_excluded = vec![false; size];
        fn mark_voltage_lte_excluded(mask: &mut [bool], node: usize) {
            if node == 0 {
                return;
            }
            if let Some(slot) = mask.get_mut(node - 1) {
                *slot = true;
            }
        }
        for &idx in &voltage_lte_excluded_nodes {
            if let Some(slot) = solution_lte_excluded.get_mut(idx) {
                *slot = true;
            }
        }
        for node in circuit.xspice_ideal_voltage_constraint_nodes() {
            mark_voltage_lte_excluded(&mut solution_lte_excluded, node);
        }
        for idx in 0..circuit.voltage_sources.len() {
            mark_voltage_lte_excluded(
                &mut solution_lte_excluded,
                circuit.voltage_sources.node_pos[idx],
            );
            mark_voltage_lte_excluded(
                &mut solution_lte_excluded,
                circuit.voltage_sources.node_neg[idx],
            );
        }
        for idx in 0..circuit.vcvs.len() {
            mark_voltage_lte_excluded(&mut solution_lte_excluded, circuit.vcvs.node_pos[idx]);
            mark_voltage_lte_excluded(&mut solution_lte_excluded, circuit.vcvs.node_neg[idx]);
        }
        for idx in 0..circuit.ccvs.len() {
            mark_voltage_lte_excluded(&mut solution_lte_excluded, circuit.ccvs.node_pos[idx]);
            mark_voltage_lte_excluded(&mut solution_lte_excluded, circuit.ccvs.node_neg[idx]);
        }
        for source in &circuit.behavioral_sources.voltage_sources {
            if !source.excludes_output_from_transient_voltage_lte() {
                continue;
            }
            for node in [source.node_pos, source.node_neg] {
                mark_voltage_lte_excluded(&mut solution_lte_excluded, node);
            }
        }
        let mut propagated_behavioral_exclusion = true;
        while propagated_behavioral_exclusion {
            propagated_behavioral_exclusion = false;
            for source in &circuit.behavioral_sources.voltage_sources {
                let bound_indices: Vec<usize> = source.bound_solution_indices().collect();
                if bound_indices.is_empty()
                    || !bound_indices
                        .iter()
                        .all(|idx| solution_lte_excluded.get(*idx).copied().unwrap_or(false))
                {
                    continue;
                }

                for node in [source.node_pos, source.node_neg] {
                    let Some(idx) = node.checked_sub(1) else {
                        continue;
                    };
                    if let Some(slot) = solution_lte_excluded.get_mut(idx)
                        && !*slot
                    {
                        *slot = true;
                        propagated_behavioral_exclusion = true;
                    }
                }
            }
        }
        voltage_lte_excluded_nodes.extend(
            solution_lte_excluded
                .iter()
                .take(num_nodes)
                .enumerate()
                .filter_map(|(idx, excluded)| (*excluded).then_some(idx)),
        );
        voltage_lte_excluded_nodes.sort_unstable();
        voltage_lte_excluded_nodes.dedup();
        let mut xyce_lte_excluded_indices = Vec::new();
        // Capacitor lead-current branches are algebraic currents, not
        // integration states, and must never drive LTE rejection or
        // accepted-reference timestep control.
        for branch_ordinal in circuit
            .capacitors
            .ic_branch_indices
            .iter()
            .flatten()
            .copied()
        {
            let matrix_index = num_nodes + branch_ordinal - 1;
            xyce_lte_excluded_indices.push(matrix_index);
            if let Some(excluded) = solution_lte_excluded.get_mut(matrix_index) {
                *excluded = true;
            }
        }
        for binding in &circuit.coupled_inductor_pairs {
            for branch in [binding.branch1_ordinal, binding.branch2_ordinal] {
                if branch > 0 {
                    xyce_lte_excluded_indices.push(num_nodes + branch - 1);
                }
            }
        }
        for binding in &circuit.multi_winding_transformers {
            xyce_lte_excluded_indices.extend(
                binding
                    .branch_ordinals
                    .iter()
                    .filter(|branch| **branch > 0)
                    .map(|branch| num_nodes + *branch - 1),
            );
        }
        xyce_lte_excluded_indices.sort_unstable();
        xyce_lte_excluded_indices.dedup();
        let nonlinear_terminal_solution_indices = Self::nonlinear_terminal_solution_indices(
            &circuit,
            &solution_lte_excluded,
            numerical.timestep,
        );

        // Grid-locked stepping: the configured grid (filtered to points after
        // the start) is the mandatory target-sample sequence, and the run
        // ends at its last point.  The solver may accept bounded internal
        // points between targets when the requested interval exceeds the
        // resolved maximum step; those points preserve history-coupled device
        // dynamics while the target itself is still landed on exactly.  The
        // engine records both target and internal points so consumers can
        // interpolate the requested grid. Source-activity biasing, LTE
        // rejection, and every timestep-controller proposal are bypassed while
        // locked; Newton (with its dt-preserving rescue) is the sole acceptance
        // authority. Accepted-reference modes still restart integration
        // history at source breakpoints and compute LTE for Xyce's order-
        // selection trial; the estimate cannot reject a prescribed target.
        let (locked_grid, locked_step_sizes): (Option<Vec<Value>>, Option<Vec<Value>>) = self
            .config
            .locked_time_grid
            .as_ref()
            .map(|grid| {
                let (grid, steps) = Self::normalized_locked_time_schedule(
                    grid,
                    self.config
                        .locked_time_step_sizes
                        .as_deref()
                        .map(|steps| steps.as_slice()),
                    t,
                );
                (Some(grid), steps)
            })
            .unwrap_or((None, None));
        let mut locked_cursor = 0usize;
        // A linear circuit's steps are also held to what a straight line
        // between its points can miss of each stored charge. A one-way event
        // bridge drives the same native storage as an independent source,
        // even though the bridge participates in Newton. Compact models and
        // switches keep the grids of their own charge estimates, with an
        // initial condition as without one.
        let native_storage = !circuit.capacitors.is_empty() || !circuit.inductors.is_empty();
        let adaptive_storage =
            numerical.timestep == TimestepPolicy::Native && locked_grid.is_none();
        let smooth_storage = adaptive_storage
            && (native_storage || circuit.has_any_veriloga_devices())
            && (is_strictly_linear_transient
                || (circuit.supports_native_storage_interpolation()
                    && !Self::xspice_state_escapes_device_truncation(&circuit)));
        let storage_interpolation_relative =
            smooth_storage.then(|| transient_lte_reltol.powf(2. / 3.));
        // A segment run from a live image (a PSS event-shooting traversal)
        // continues the run the image was captured from: its locked mesh
        // fixes where it lands, but a landing on a source breakpoint is
        // solved as the free run solves it (sources at their left limit, the
        // integrator restarted on leaving it), so one period of the map is
        // one period of the transient. It also cuts a locked step where an
        // ideal switch crosses its threshold, so the period map moves the
        // switch's change with the state.
        let segment_from_image = locked_grid.is_some() && image.is_some();
        let splits_switch_thresholds = segment_from_image
            && (!circuit.vswitches.is_empty()
                || !circuit.iswitches.is_empty()
                || circuit
                    .xspice_instances
                    .iter()
                    .any(|instance| instance.event_state().is_some()));
        let tstop = match locked_grid.as_ref().and_then(|grid| grid.last()) {
            Some(&last) => last.min(tstop),
            None => tstop,
        };
        let mut switch_crossings =
            switch_crossing::SwitchCrossings::over(image.map_or(0.0, |image| tstop - image.time));
        const LOCKED_MAX_RETRIES: usize = 8;
        // ngspice leaves both the UIC stop and source corners at order
        // one. Carrying trapezoidal current across either leaves alternating
        // voltage errors for many steps. Preserve opt-in replay elsewhere.
        let locked_edge_order = ngspice_uic_step.is_some()
            || (locked_grid.is_some()
                && std::env::var("RSPICE_GRID_LOCKED_EDGE_ORDER").as_deref() == Ok("1"));
        // Initialize capacitor voltage history from DC solution
        for (cap_idx, cap) in circuit.capacitors.stamps.iter().enumerate() {
            let np = cap.pp.row;
            let nn = cap.nn.row;
            let v_dc = if np == 0 { 0.0 } else { solution[np - 1] }
                - if nn == 0 { 0.0 } else { solution[nn - 1] };
            circuit.capacitors.v_prev[cap_idx] = v_dc;
            circuit.capacitors.v_prev_prev[cap_idx] = v_dc;
            circuit.capacitors.v_prev_prev_prev[cap_idx] = v_dc;
            log::trace!(
                "Capacitor {} init: v_dc={:.4}, np={}, nn={}",
                circuit.capacitors.names[cap_idx],
                v_dc,
                np,
                nn
            );
        }
        circuit
            .capacitors
            .initialize_solution_dependent_from_dc(&solution, 0.0);
        if record_device_op_traces {
            // The initial report is created before capacitor histories are
            // initialized. Refresh its sample so solution-dependent C probes
            // expose the DC-evaluated capacitance at t=0.
            retained_result_values =
                retained_result_values.saturating_add(result_rows::record_first_device_ops(
                    &mut result,
                    &mut rows,
                    SavedDeviceOps::keep(
                        saved_device_ops,
                        circuit
                            .initial_transient_device_op_report(&solution)
                            .map_err(SimulationError::Circuit)?,
                    ),
                    &Self::veriloga_terminal_meter_observables(&circuit, &solution)?,
                )?);
            self.ensure_transient_result_limits(retained_result_values)?;
        }

        // Initialize inductor current and voltage history from DC solution
        for l_idx in 0..circuit.inductors.names.len() {
            let np = circuit.inductors.node_pos[l_idx];
            let nn = circuit.inductors.node_neg[l_idx];
            let br = circuit.inductors.branch_indices[l_idx];

            // Initialize voltage across inductor from DC solution
            let v_dc = if np == 0 { 0.0 } else { solution[np - 1] }
                - if nn == 0 { 0.0 } else { solution[nn - 1] };
            circuit.inductors.v_prev[l_idx] = v_dc;

            // Initialize branch currents from DC solution
            if br > 0 {
                let br_idx = circuit.num_nodes() + br - 1;
                let i_dc = solution[br_idx];
                circuit.inductors.i_prev[l_idx] = i_dc;
                circuit.inductors.i_prev_prev[l_idx] = i_dc;
                circuit.inductors.i_prev_prev_prev[l_idx] = i_dc;
            }
        }
        circuit.update_coupled_inductor_pair_state(&solution);
        circuit.update_multi_winding_transformer_state(&solution);

        // ngspice keeps `CKTgmin` live in every analysis mode. Establish the
        // production transient floor after DC startup but before checkpoint
        // injection and BJT/diode history construction. The setter can
        // invalidate nonlinear caches when the value changes, so injection
        // must remain the last writer of restored accepted device state.
        circuit.set_semiconductor_junction_gmin(
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target),
        );
        // The accepted transient boundary is never a DC operating-point
        // evaluation phase. The first transient stamp would clear these
        // modes anyway; establish that canonical phase before a possible t=0
        // checkpoint so resume and uninterrupted execution start identically.
        circuit.set_b3soi_operating_point_mode(false);
        circuit.set_xyce_memristor_operating_point_mode(false);
        // Xyce's initJctFlag and initFixFlag hold only while dcopFlag is set
        // (N_DEV_SolverState.C:386-422), so no classic MOS startup state, the
        // `OFF` hold that lasts its operating point among them, reaches a
        // transient load.
        if numerical.nonlinear == NonlinearPolicy::Xyce {
            circuit.skip_operating_point_startup();
        }

        // Seed transient line bookkeeping before checkpoint injection. A
        // supported scalar lossless checkpoint replaces the seed with its
        // complete accepted delay history; unsupported distributed/coupled
        // line state fails closed during injection instead of starting a new
        // wave trajectory at the seam.
        let line_seed = if !resumed && uic_requested {
            ReactiveHistorySeed::UicStartup
        } else {
            ReactiveHistorySeed::SolvedBias
        };
        let tline_dc_refs = Self::initialize_tline_history_for_startup(
            &mut circuit,
            &solution,
            resume_time,
            line_seed,
        );
        let coupled_tline_refs =
            Self::initialize_coupled_tline_history(&mut circuit, &solution, resume_time);

        // Decode every engine-owned junction history/cache into temporary
        // runtime pieces before checkpoint injection mutates the circuit. An
        // image without junction history is admitted here only when the live
        // elaboration has no junction device.
        if let Some(checkpoint) = resume {
            self.ensure_transport_history_bytes(checkpoint.transport_copy_bytes())?;
        }
        let restored_accepted_junction_history = resume
            .map(|checkpoint| checkpoint.restore_accepted_junction_transient_history(&circuit))
            .transpose()?;
        if let Some(restored) = &restored_accepted_junction_history {
            let wrong_phase_model = match self.config.gp_transient_phase_model {
                crate::config::GpTransientPhaseModel::ExactDelay => {
                    restored.bjt.weil_phase.iter().any(Option::is_some)
                }
                crate::config::GpTransientPhaseModel::NgspiceWeil => {
                    restored.bjt.phase.iter().any(Option::is_some)
                }
            };
            if wrong_phase_model {
                return Err(SimulationError::Circuit(
                    "checkpoint GP phase history does not match the selected transient phase model"
                        .into(),
                ));
            }
        }
        let exact_runtime_resume_blockers = resume
            .filter(|checkpoint| {
                matches!(
                    checkpoint.accepted_integration_runtime(),
                    AcceptedIntegrationRuntime::Exact(_)
                )
            })
            .map_or_else(Vec::new, |_| {
                Self::exact_integration_runtime_resume_blockers(
                    &circuit,
                    usize::from(resume_time > 0.0),
                )
            });
        let (uses_xyce_static_residual, has_direct_dae_static_residual) = resume
            .and_then(
                |checkpoint| match checkpoint.accepted_integration_runtime() {
                    AcceptedIntegrationRuntime::Exact(runtime) => Some((
                        runtime.xyce_static_residual.is_some(),
                        runtime.direct_dae_static_residual.is_some(),
                    )),
                    AcceptedIntegrationRuntime::RestartNormalized(_) => None,
                },
            )
            .unwrap_or((false, false));
        let restored_accepted_integration_runtime = resume
            .map(|checkpoint| {
                checkpoint.validated_accepted_integration_runtime(
                    AcceptedIntegrationRuntimeTarget {
                        lte_estimator: &lte_estimator,
                        uses_trapgear: fixed_method.is_none(),
                        uses_xyce_static_residual,
                        uses_direct_dae: uses_direct_xyce_dae,
                        has_direct_dae_static_residual,
                        uses_damped_newton: uses_xyce_damped_solver,
                        expected_resume_blockers: &exact_runtime_resume_blockers,
                    },
                )
            })
            .transpose()
            .map_err(SimulationError::Circuit)?;
        // A segment from a live image leaves its time as a restart-normalized
        // resume does: from a breakpoint, its histories taken from the image's
        // accepted solution.
        let resume_is_restart_normalized = image.is_some()
            || matches!(
                restored_accepted_integration_runtime,
                Some(ValidatedAcceptedIntegrationRuntime::RestartNormalized(_))
            );
        if resume_is_restart_normalized {
            xyce_lte_restart_first_step = lte_estimator.uses_accepted_solution_reference();
            if fixed_method.is_none() {
                trapgear.restart_from(&solution);
            }
        }

        // A segment's image holds its devices' accepted state already; only
        // the Verilog-A event they hold pending is read from it.
        if let Some(image) = image {
            if let Some(solver) = &image.solver {
                matrix
                    .restore_solver_checkpoint(solver)
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?;
            }
            (
                pending_veriloga_event_time,
                pending_analog_model_event,
                pending_landing_serves_activation,
            ) = accepted_veriloga_event_time(
                &mut circuit,
                &mut veriloga_floor_grid,
                (resume_time, false),
                timestep.hard_min_dt(),
                (tstop, max_step),
                breakpoints.next_after(resume_time),
            )?;
        }
        // Resume: replace the flat (DC-style) reactive and transmission-line
        // histories written above with the exact checkpointed state.
        if let Some(checkpoint) = resume {
            checkpoint
                .restore_solver_state(&mut matrix)
                .map_err(SimulationError::Circuit)?;
            checkpoint
                .inject(&mut circuit)
                .map_err(SimulationError::Circuit)?;
            // The first resumed step needs the restored queue's head, which
            // is independent of the breakpoints requested by model bodies.
            // Recollecting activations replaces the temporary schedule, so
            // merge the accepted model requests back into that schedule.
            if circuit.has_xspice_event_driven_devices() {
                Self::collect_xspice_runtime_breakpoints(
                    &mut circuit,
                    &mut breakpoints,
                    resume_time,
                    (tstop, max_step),
                    false,
                )?;
                restore_model_schedule(&mut breakpoints, checkpoint);
            }
            (
                pending_veriloga_event_time,
                pending_analog_model_event,
                pending_landing_serves_activation,
            ) = accepted_veriloga_event_time(
                &mut circuit,
                &mut veriloga_floor_grid,
                (resume_time, false),
                timestep.hard_min_dt(),
                (tstop, max_step),
                breakpoints.next_after(resume_time),
            )?;
            if circuit.has_any_veriloga_devices()
                && let Some(bound) = circuit
                    .veriloga_timestep_bound()
                    .map_err(SimulationError::Circuit)?
                    .map(|bound| {
                        reconciled_model_bound(
                            resume_time,
                            bound,
                            pending_veriloga_event_time,
                            timestep.hard_min_dt(),
                        )
                    })
                && bound.max(timestep.hard_min_dt()) < timestep.dt()
            {
                timestep.force_step(bound.max(timestep.hard_min_dt()).min(max_step));
            }
            // The first resumed sample represents the accepted checkpoint
            // state. A PEM store can deliberately retain its last finite
            // resistance while the instantaneous conductance is zero, so its
            // checkpointed value must replace the freshly built binding's
            // default before the seam sample is exposed.
            for (trace, binding) in result.store_traces.iter_mut().zip(&circuit.xyce_memristors) {
                if let Some(first) = trace.values.first_mut() {
                    *first = binding.resistance_store;
                }
            }
            for (derived_index, &branch) in derived_branch_currents.iter().enumerate() {
                if !matches!(
                    branch.kind,
                    DerivedTransientBranchCurrentKind::XyceMemristor
                ) {
                    continue;
                }
                let current = Self::derived_transient_branch_current(
                    &mut circuit,
                    &solution,
                    (resume_time, SourceTimeSide::Published),
                    None,
                    branch,
                )?;
                rows.amend_first_current(circuit.num_branches() + derived_index, current)?;
            }
            // The checkpointed companion history is authoritative for the
            // accepted capacitor lead current across an integration restart.
            for (capacitor, branch_ordinal) in circuit
                .capacitors
                .ic_branch_indices
                .iter()
                .copied()
                .enumerate()
            {
                let Some(branch_ordinal) = branch_ordinal else {
                    continue;
                };
                let current = circuit.transient_lead_current(
                    branch_ordinal - 1,
                    &solution,
                    circuit.capacitors.i_prev[capacitor],
                );
                rows.amend_first_current(branch_ordinal - 1, current)?;
            }
        }

        if record_xspice_event_traces {
            circuit.fill_xspice_digital_snapshot(&mut digital_snapshot);
            fill_digital_event_codes(&digital_snapshot, &mut digital_event_codes);
            result.record_digital_snapshot(
                resume_time,
                &digital_snapshot,
                &mut digital_trace_indices,
                &capture_plan.event_nodes,
            );
            circuit.fill_xspice_real_snapshot(&mut real_snapshot);
            for &(node, value) in &real_snapshot {
                hdl_variables.record_net_state(&mut result, resume_time, node, value);
            }
            result.record_real_snapshot(
                resume_time,
                &real_snapshot,
                &mut real_trace_indices,
                &capture_plan.event_nodes,
            );
            hdl_variables.record(&mut result, &mut circuit, resume_time);
            real_snapshot.retain(|&(_, value)| {
                rspice_veriloga_runtime::real_net::RealSlot::from_abi(value)
                    .state()
                    .is_none()
            });
        }
        // A digital node the run records has a trace by now.
        crate::analysis::measure_signals::digital::refuse_unrecorded(netlist, &result, abort)?;
        // Initial values use the same retained-node contract as later changes.
        for &(node, value) in &digital_snapshot {
            if node > 0
                && capture_plan
                    .event_nodes
                    .get(node - 1)
                    .copied()
                    .unwrap_or(false)
            {
                event_changes.push(crate::abort_signal::TransientEventChange {
                    time: resume_time,
                    node,
                    value: crate::abort_signal::TransientEventValue::Digital(
                        crate::abort_signal::DigitalEventCode(value.event_code()),
                    ),
                });
            }
        }
        for &(node, value) in &real_snapshot {
            if node > 0
                && capture_plan
                    .event_nodes
                    .get(node - 1)
                    .copied()
                    .unwrap_or(false)
            {
                event_changes.push(crate::abort_signal::TransientEventChange {
                    time: resume_time,
                    node,
                    value: crate::abort_signal::TransientEventValue::Real(value),
                });
            }
        }
        retained_result_values =
            Self::transient_result_value_count(&result).saturating_add(rows.unfilled_values());
        if let Some(trace) = integral_trace {
            let mut trace = trace.borrow_mut();
            trace.initialize(&circuit);
            self.ensure_result_values(retained_result_values.saturating_add(trace.names.len()))?;
            retained_result_values = retained_result_values.saturating_add(trace.record(&circuit)?);
        }
        self.ensure_transient_result_limits(retained_result_values)?;
        if !circuit
            .bjts
            .devices
            .iter()
            .any(|bjt| bjt.legacy_excess_phase_delay() != 0.0)
        {
            abort.observe_transient_sample(result.observable_sample(
                rows.observed(),
                &digital_event_codes,
                &sample_buses,
                &real_snapshot,
                Some(&event_changes),
            ));
        }

        // OneStep's qHistory[0] is the accepted MutIndNonLin2 LOI vector,
        // not a value reconstructed from a later Newton iterate.  Seed the
        // Core snapshots only after DC/checkpoint histories are authoritative.
        circuit.initialize_xyce_core_q_histories();
        let mut xyce_direct_accepted_q = uses_direct_xyce_dae.then(|| Vec::with_capacity(size));
        if let Some(accepted_q) = xyce_direct_accepted_q.as_mut() {
            circuit
                .initialize_direct_xyce_accepted_q(accepted_q)
                .map_err(SimulationError::Circuit)?;
        }
        // All device histories share accepted timestep provenance, including
        // the MOS history used by passive-device truncation. Restore both
        // intervals even when that device family is absent; seeding them with
        // zero would skip truncation and order promotion after exact resume.
        // Restart-normalized checkpoints already carry zero intervals.
        let (accepted_dt_seed, accepted_dt_prev_seed) = restored_accepted_junction_history
            .as_ref()
            .map_or((hinted_max_step, hinted_max_step), |restored| {
                (
                    restored.bjt.accepted_dt_prev,
                    restored.bjt.accepted_dt_prev_prev,
                )
            });
        // Only a fresh UIC startup stands in for ngspice's single
        // `MODEINITJCT|MODETRANOP|MODEUIC` device load, which is the one place
        // either reference reads a device-line `IC=` vector. A resumed run is
        // already mid-trajectory and an ordinary startup has a solved bias.
        let reactive_seed = if !resumed && uic_requested {
            ReactiveHistorySeed::UicStartup
        } else {
            ReactiveHistorySeed::SolvedBias
        };
        // Restored BJT lanes are already validated and owned by this run.
        // Avoid allocating and evaluating a fresh history only to discard it.
        let mut bjt_history = if restored_accepted_junction_history.is_some() {
            BjtTransientHistory::default()
        } else {
            Self::initialize_bjt_history(&circuit, &solution, reactive_seed)?
        };
        if restored_accepted_junction_history.is_none() {
            Self::initialize_bjt_phase_history_for_model(
                &circuit,
                &mut bjt_history,
                self.config.gp_transient_phase_model,
                &self.config.resource_limits,
            )?;
        }
        let mut vbic_snapshot_cache = vec![None; circuit.bjts.devices.len()];
        // On a fresh run, ngspice seeds CKTdeltaOld[] with maxstep before the
        // first transient point. Mirror that only at startup so early
        // device-local truncation/order checks see the same history.
        bjt_history.accepted_dt_prev = accepted_dt_seed;
        bjt_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut jfet_history = Self::initialize_jfet_history(&circuit, &solution, reactive_seed);
        jfet_history.accepted_dt_prev = accepted_dt_seed;
        jfet_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut diode_history = Self::initialize_diode_history(&circuit, &solution, reactive_seed);
        diode_history.accepted_dt_prev = accepted_dt_seed;
        diode_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut bsim3_history = Self::initialize_bsim3_history(&circuit, &solution);
        bsim3_history.accepted_dt_prev = accepted_dt_seed;
        bsim3_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut bsim4_history = Self::initialize_bsim4_history(&circuit, &solution);
        bsim4_history.accepted_dt_prev = accepted_dt_seed;
        bsim4_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut mosfet_history =
            Self::initialize_mosfet_history(&circuit, &solution, reactive_seed);
        mosfet_history.accepted_dt_prev = accepted_dt_seed;
        mosfet_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        if let Some(restored) = restored_accepted_junction_history {
            bsim3_history = restored.bsim3;
            bsim4_history = restored.bsim4;
            mosfet_history = restored.mosfet;
            bjt_history = restored.bjt;
            diode_history = restored.diode;
            jfet_history = restored.jfet;
            vbic_snapshot_cache = restored.vbic_snapshot_cache;
        }

        let has_line_events =
            charge_event::circuit::PreparedEventCircuit::supports_scalar_line_events(&circuit)
                && bjt_history.weil_phase.iter().all(Option::is_none);
        let physical_sources = if bjt_history.phase.iter().any(Option::is_some)
            || has_line_events
            || has_linear_events
        {
            Some(Self::collect_physical_source_events(
                &circuit,
                tstop,
                &self.config.resource_limits,
                abort,
            )?)
        } else {
            None
        };
        // A resume observes newly accepted actions only, not the past impulse
        // at its already accepted checkpoint seam.
        let physical_impulse_plan = if physical_sources.is_some() {
            let (plan, added_values) = impulses::initialize(
                &mut result,
                rows.time(),
                &circuit,
                &derived_branch_currents,
                &physical_options,
                physical_flux_tolerance,
                retained_result_values.saturating_add(retained_scheduled_checkpoint_values),
                abort,
            )?;
            retained_result_values = retained_result_values.saturating_add(added_values);
            if let Some(events) = sink_events.as_mut() {
                events.declare_impulses(&mut rows, &result)?;
            }
            Some(plan)
        } else {
            None
        };
        // Whether the row published at the latest accepted point came from
        // another solution than the restart state the integration leaves
        // from: a physical startup's operating point, or an event's left
        // limit. A checkpoint taken there carries that row.
        let mut published_row_is_not_restart_state =
            resume.is_some_and(|checkpoint| checkpoint.published_row().is_some());
        if !resumed && let Some(plan) = &physical_impulse_plan {
            let (startup, observation) = self.transition_physical_startup_with_observation(
                state_commit::physical_event::PhysicalStartupTargets {
                    circuit: &mut circuit,
                    solution: &mut solution,
                    history: &mut bjt_history,
                    diode_history: &mut diode_history,
                    operating_point: accepted_transient_op,
                },
                &physical_options,
                physical_flux_tolerance,
                abort,
                |point| {
                    plan.prepare(
                        &mut result,
                        rows.time(),
                        point,
                        retained_result_values.saturating_add(retained_scheduled_checkpoint_values),
                        &self.config.resource_limits,
                        abort,
                    )
                },
            )?;
            retained_result_values = retained_result_values.saturating_add(observation.commit());
            log::debug!(
                "Physical startup source impulses (MNA coordinate, C): {:?}",
                startup.impulses
            );
            self.update_transient_nonlinear_devices(&mut circuit, matrix.team(), &solution)?;
            trapgear.restart_from(&solution);
            lte_estimator.restart_history_from(&solution);
            // The integration leaves t = 0 from the outgoing state, a right
            // limit. The t = 0 row stays the operating point (or the UIC
            // point) it was seeded with, as SPICE publishes it.
            published_row_is_not_restart_state = true;
        }

        let restart_source_side = if published_row_is_not_restart_state {
            SourceTimeSide::RightLimit
        } else {
            seam_side
        };
        if resumed {
            // Derived branches are initialized before checkpoint injection
            // and before integration-owned junction history exists. Rebuild
            // the seam only after both state owners are authoritative so a
            // native diode includes its exact committed dQ/dt contribution.
            let solved_branch_count = circuit.num_branches();
            for (derived_index, branch) in derived_branch_currents.iter().enumerate() {
                let branch_index = solved_branch_count + derived_index;
                if rows.last_row().branch_current(branch_index).is_some() {
                    let current = Self::derived_transient_branch_current(
                        &mut circuit,
                        &solution,
                        (resume_time, restart_source_side),
                        Some(&diode_history),
                        *branch,
                    )?;
                    rows.amend_first_current(branch_index, current)?;
                }
            }
        }

        if !current_limits.is_empty() {
            current_limits::accept(
                &mut current_limits,
                current_limits::LimitPoint {
                    matrix: &mut matrix,
                    physical: published_row_is_not_restart_state,
                    time: resume_time,
                    side: restart_source_side,
                    options: &physical_options,
                    flux_tolerance: physical_flux_tolerance,
                },
                &mut circuit,
                &solution,
                &derived_branch_currents,
                &diode_history,
                abort,
            )?;
            current_limits::initial(&current_limits, &mut rows, &mut result.store_traces)?;
        }
        if resumed && record_device_op_traces {
            // The initial seam report was created before checkpoint injection
            // and before the accepted terminal-current history was installed.
            // Recording at the same sample index overwrites it in place with
            // restored diode/BJT caches and exact accepted BJT lead currents.
            retained_result_values =
                retained_result_values.saturating_add(result_rows::record_first_device_ops(
                    &mut result,
                    &mut rows,
                    SavedDeviceOps::keep(
                        saved_device_ops,
                        circuit
                            .transient_device_op_report(
                                &solution,
                                &diode_history.cqd_prev,
                                &bjt_history.accepted_terminal_currents,
                                Some(&bjt_history.accepted_external_bc_current),
                                Some([
                                    &jfet_history.accepted_cqgs,
                                    &jfet_history.accepted_cqgd,
                                    &jfet_history.accepted_cqds,
                                ]),
                                Some(&mosfet_history.accepted_displacement_currents),
                            )
                            .map_err(SimulationError::Circuit)?,
                    ),
                    &Self::veriloga_terminal_meter_observables(&circuit, &solution)?,
                )?);
            self.ensure_transient_result_limits(retained_result_values)?;
        }
        // A checkpoint taken where the published row was not the restart
        // state (a startup's operating point, an event's left limit) carries
        // that row, and the resumed run publishes it as its first.
        if let Some(row) = resume.and_then(TransientCheckpoint::published_row) {
            row.publish_as_first_row(&mut result, &mut rows)?;
        }

        if physical_sources.is_some() {
            abort.observe_transient_sample(result.observable_sample(
                rows.observed(),
                &digital_event_codes,
                &sample_buses,
                &real_snapshot,
                Some(&event_changes),
            ));
        }

        // Companion stamp slots resolved once against the frozen pattern:
        // the per-iteration charge companions then stamp through direct CSC
        // indices instead of a hash lookup per matrix entry.
        let mosfet_companion_slots = Self::link_mosfet_companion_slots(&circuit, &matrix);
        let vdmos_companion_slots = Self::link_vdmos_companion_slots(&circuit, &matrix);
        let mut vdmos_history = Self::initialize_vdmos_history(&circuit, &solution);
        vdmos_history.accepted_dt_prev = accepted_dt_seed;
        vdmos_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let mut b3soi_history = Self::initialize_b3soi_history(&circuit, &solution);
        b3soi_history.accepted_dt_prev = accepted_dt_seed;
        b3soi_history.accepted_dt_prev_prev = accepted_dt_prev_seed;
        let ideal_output_pairs = circuit.ideal_voltage_output_pairs();

        // Xyce OneStep carries the accepted physical static residual into its
        // next order-2 transient step.  The vector is refreshed only after an
        // accepted point so rejected Newton attempts never contaminate it.
        let mut xyce_static_history: Option<Vec<Value>> = None;
        // The direct Level-2 Core path owns a separate physical history.  It
        // must not consume the legacy matrix-probe residual above.
        let mut xyce_direct_static_history: Option<Vec<Value>> = None;

        /// Log how far a run has come, every two seconds of it. `last` is when it did
        /// so before, where it is to at all.
        fn log_progress(
            last: &mut Option<crate::time_compat::Instant>,
            step_attempts: usize,
            (time, stop): (Value, Value),
            dt: Value,
        ) {
            if last
                .as_ref()
                .is_some_and(|last| last.elapsed().as_secs() >= 2)
            {
                log::info!(
                    "Transient progress: t={time:.12e}s / {stop:.3e}s ({:.1}%), dt={dt:.3e}, {step_attempts} step attempts",
                    (time / stop) * 100.0,
                );
                *last = Some(crate::time_compat::Instant::now());
            }
        }

        // Main transient loop
        let mut retry_count = 0;
        // A plain Newton attempt that failed retries its step once with the
        // merit globalization before the timestep is cut.
        let mut merit_retry_pending = false;
        let mut total_merit_retries: usize = 0;
        // The part of `retry_count` spent moving a converged candidate's
        // endpoint back onto a Verilog-A event root. Those rejections are
        // timestep control, not evidence that Newton needs its trust region
        // (`newton_recovery_retries`). Reset with `retry_count`.
        let mut event_refinement_retries = 0;
        // Diagnostic of a trial this STEP refused to evaluate finitely, with
        // the time and step it was tried at. A rejected trial costs the run
        // nothing while a retry remains, so the message only surfaces once the
        // recovery budget is exhausted -- and then it must surface, because
        // "convergence failed" alone hides the instance and the voltages that
        // produced NaN.
        //
        // It outlives the attempt that recorded it. A step whose first
        // attempts hit a domain edge and whose last one merely ran out of
        // Newton iterations was still fighting that edge, and which retry
        // finally shrank dt past it is exactly what an iteration count cannot
        // say. Cleared when a step is accepted, beside the retry budget whose
        // lifetime it shares.
        let mut nonfinite_trial_failure: Option<(String, Value, Value)> = None;
        let mut veriloga_event_refinement_count = 0_usize;
        // The run of consecutive cuts from the latest accepted point to a
        // model's root that each took no less than half what the cut before
        // took, and what the latest cut to such a root took; see
        // `VERILOGA_ROOT_CHORD_CUTS`.
        let mut model_root_slow_cuts = 0_usize;
        let mut model_root_last_cut: Option<Value> = None;
        let resumed_event = resume.and_then(TransientCheckpoint::event_restart);
        // A floor probe suppresses a repeat only at the very same accepted
        // point (`VERILOGA_ROOT_CHORD_CUTS`).
        let mut model_root_probe_landing = resumed_event
            .filter(|state| state.probe_at_landing)
            .map(|_| resume_time);
        // The step the controller was proposing when a Verilog-A event root
        // first rejected a candidate, held until a step is accepted that is
        // not one of that chase's own landings.
        //
        // A chase re-solves one interval at ever shorter widths, and each of
        // those widths reaches both the breakpoint manager's saved approach
        // delta and the controller's own proposal. Restarting from either
        // after the event is solved restarts from a refinement rather than
        // from the step the event interrupted, which is the femtosecond
        // ladder the audit measured after every digital edge. Restarting from
        // this instead is the policy a native source breakpoint already gets.
        let mut veriloga_refinement_approach_step = resumed_event.map(|state| state.approach_step);
        // The earliest candidate end a chase has seen hold its Verilog-A
        // root. A landing that fires nothing stopped short of that root, which
        // still lies before this, so the step after such a landing resumes the
        // chase inside its bracket; restarting from the approach step instead
        // re-chases the whole interrupted interval after every landing. A
        // root with no zero -- `cross(ph - 0.5)` across an `idtmod` wrap --
        // never meets its expression tolerance, is chased to the resolution of
        // time, and made that re-chase quadratic in the landings it takes.
        let mut veriloga_chase_root_bound = resumed_event.and_then(|state| state.root_bound);
        // The native policy lands on a chargeless junction's turn-off and an
        // ideal switch's change; the reference policies keep their
        // simulators' own step control, and a locked grid's steps are
        // prescribed, its switches cut by `switch_crossings`.
        let mut conduction_changes = (numerical.timestep == TimestepPolicy::Native
            && locked_grid.is_none())
        .then(|| conduction_change::ConductionChanges::new(&circuit))
        .flatten();
        // Consecutive re-chases of a landed root that fell back onto its
        // landing; see `VERILOGA_ROOT_STAGNATION_FRACTION`.
        let mut stagnant_root_landings = resumed_event.map_or(0, |state| state.stagnant_landings);
        // Xyce's OneStep/Gear12 `nef_` counts every rejected attempt, including
        // Newton failures and LTE failures, and is reset only after a point is
        // accepted.  Keep that integration-state counter separate from the
        // broader recovery budget used by the native/ngspice paths.
        let mut xyce_step_failure_count = 0_usize;
        let mut total_step_attempts = 0_usize;
        let mut total_quiet_steps = 0_usize;
        let mut stale_accept_count = 0;
        // Recovery events left before the force-accept caps disarm; see
        // `FORCE_ACCEPT_COOLDOWN_RETRIES`.
        let mut force_accept_cooldown = 0_usize;
        let mut trap_order = order_after_restart;
        // The rule of the next step that the trapezoid is to take.
        let mut next_trapezoid_step = TrapezoidStep::Plain;
        // The errors of nested `ddt`s that the trapezoid carries on and on.
        #[cfg(not(feature = "veriloga"))]
        let carried_errors = CarriedErrors::default();
        #[cfg(feature = "veriloga")]
        let mut carried_errors = {
            self.warn_of_third_derivatives(&circuit);
            if resume_is_restart_normalized {
                carried_error::release(&mut circuit);
            }
            CarriedErrors::new(&circuit)
        };
        // Whether the next step leaves a restart of the integration, which
        // backward Euler's order does not show ([`AcceptedStep::restart`]).
        let mut restart_pending = true;
        const MAX_RETRIES: usize = 200; // Maximum recovery retries per timepoint
        const MAX_VERILOGA_EVENT_REFINEMENTS: usize = 64;
        // A landed chase whose next root falls nearer its landed point than
        // this share of the attempted interval, more than
        // `VERILOGA_ROOT_STAGNATION_LANDINGS` times in a row, is stagnating,
        // and the bracket is halved instead of landing again.
        const VERILOGA_ROOT_STAGNATION_FRACTION: Value = 1.0e-3;
        // A chase whose chords have stopped converging on a model's root asks
        // whether the crossing is the accepted point's own. After this many
        // consecutive cuts from one accepted point that each took no less
        // than half what the cut before took, closing on the root no faster
        // than halving the candidate would, its next such cut is replaced by
        // a candidate one solver floor long. A solution that steps at the
        // accepted point leaves the chord's root at much the same share of
        // every shorter candidate, so the cuts shrink slowly: C4's comparator
        // at 1.91 us cut 1.4e-16, 9.0e-17, 6.4e-17 and 4.8e-17 s. A chord
        // across a smooth crossing closes on it at the rate the crossing's
        // curvature over the candidate sets, and it is that rate the cuts are
        // counted for, not their number: on `-cos` from 6 ps out each cut is
        // a hundredth of the one before, and the chase needs five of them to
        // reach the solver floor.
        //
        // The probe is not asked again from the point it landed on. A chase
        // from there that still finds the root ahead has had its answer: the
        // crossing is not that point's own, and asking one floor later is the
        // same question.
        const VERILOGA_ROOT_CHORD_CUTS: usize = 4;
        const LINEARIZED_STARTUP_RECOVERY_POINTS: usize = 96;
        // Keep cancellation responsiveness tight for large transient decks where a
        // single accepted step can still be expensive.
        const ABORT_CHECK_INTERVAL: usize = 16;
        let progress_logging_enabled = log::log_enabled!(log::Level::Info);
        let mut last_progress_log = progress_logging_enabled.then(crate::time_compat::Instant::now);
        let mut rhs = vec![0.0; size];
        let mut xyce_direct_vectors =
            uses_direct_xyce_dae.then(|| crate::circuit::dae::XyceDaeVectors::new(size));
        let mut xyce_direct_workspace =
            uses_direct_xyce_dae.then(|| XyceOneStepWorkspace::new(size));
        let mut xyce_direct_q_candidate = uses_direct_xyce_dae.then(|| vec![0.0; size]);
        let mut xyce_direct_static_candidate = uses_direct_xyce_dae.then(|| vec![0.0; size]);
        let classic_mos_only = numerical.nonlinear != NonlinearPolicy::Xyce
            && circuit.has_repeatable_classic_mos_transient_load();
        let mut new_solution = solution.clone();
        let mut predicted_solution = Vec::with_capacity(size);
        let mut linear_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::with_capacity(size);
        let mut bsim4_load = Bsim4TransientLoad::new(
            self,
            &circuit,
            &bsim4_history,
            &mut matrix,
            &mut rhs,
            transient_baseline_diag_gmin,
        );
        let mut network_load = NetworkLoad::new(
            self,
            &circuit,
            &mut matrix,
            &mut rhs,
            transient_baseline_diag_gmin,
        );
        let uses_direct_device_correction = bsim4_load.is_some()
            || network_load.is_some()
            || self.requires_transient_correction_form(&circuit);
        // A candidate the residual proof turns away takes one more Newton
        // iteration at that same point. Where the proof's stamp is the one
        // that iteration would build, it is kept instead of built twice.
        // The network load proves a candidate without a stamp.
        let failed_proof_stamp_serves_newton = numerical.nonlinear != NonlinearPolicy::Xyce
            && network_load.is_none()
            && circuit.transient_proof_stamp_is_newton_stamp();
        #[cfg(test)]
        let failed_proof_stamp_serves_newton =
            failed_proof_stamp_serves_newton && !residual::RESTAMP_AFTER_FAILED_PROOF.get();
        // Newton phase accounting runs only for debug logging or requested
        // phase timings. Otherwise every DiagnosticTimer below avoids the
        // underlying clock query.
        let phase_timings = self.phase_timings();
        let diagnostic_timing_enabled =
            log::log_enabled!(log::Level::Debug) || phase_timings.is_some();
        // The operating point's solves were timed with it.
        let _ = matrix.take_phase_times();
        matrix.close_newton_solve();
        abort.observe_phase(crate::abort_signal::EnginePhase::Analysis);
        let transient_wall_start = DiagnosticTimer::start(diagnostic_timing_enabled);
        let newton_iterations_at_start = self.convergence_quality().total_iterations;
        let mut total_output_nanos: u128 = 0;
        let mut total_device_evaluation_nanos: u128 = 0;
        let mut total_stamp_nanos: u128 = 0;
        let mut total_solve_nanos: u128 = 0;
        let mut total_trunc_nanos: u128 = 0;
        let mut total_trap_trial_nanos: u128 = 0;
        let mut total_acceptance_nanos: u128 = 0;
        let mut total_merit_nanos: u128 = 0;
        let mut total_postsolve_nanos: u128 = 0;
        let mut total_postsolve_update_nanos: u128 = 0;
        let mut total_postsolve_convergence_nanos: u128 = 0;
        let mut total_postsolve_residual_nanos: u128 = 0;
        let mut total_setup_nanos: u128 = 0;
        let mut total_postloop_nanos: u128 = 0;
        let mut total_top_nanos: u128 = 0;
        let mut total_tail_nanos: u128 = 0;
        let mut total_middle_nanos: u128 = 0;
        let mut total_merit_trials: usize = 0;
        let mut total_failed_attempts: usize = 0;
        // Xyce's default DampedNewton path takes full Newton steps.  Merit
        // globalization is retained as a deterministic retry only after a
        // full-step nonlinear attempt fails; it must not perturb a step that
        // already follows the source-faithful orbit.
        let mut xyce_damped_first_solver_call = true;
        let xyce_return_codes = damped_status::XyceNonlinearReturnCodes::from_timeint(
            self.config.transient_nonlinear_near_convergence,
            self.config.transient_nonlinear_small_update,
        );
        let mut xyce_damped_status = uses_xyce_damped_solver.then(|| {
            damped_status::XyceTransientDampedStatus::with_return_codes(
                self.transient_newton_iteration_budget(false),
                xyce_return_codes,
            )
        });
        // DampedNewton loads the residual and Jacobian once per candidate and
        // solves its next direction from that same load. Over a classic-MOS,
        // diode, promoted Gummel-Poon or repeatable generated Verilog-A
        // network of ordinary RC companions the assembly is a pure function
        // of the candidate and the device state its load left, so the
        // post-solve status assembly is that load.
        let xyce_damped_status_load_is_newton_load = uses_xyce_damped_solver
            && (circuit.has_repeatable_classic_mos_transient_load()
                || circuit.has_repeatable_diode_transient_load()
                || circuit.has_repeatable_gummel_poon_transient_load()
                || circuit.has_repeatable_generated_veriloga_transient_load());
        #[cfg(test)]
        let xyce_damped_status_load_is_newton_load =
            xyce_damped_status_load_is_newton_load && !residual::RESTAMP_AFTER_STATUS_LOAD.get();
        if let Some(restored_runtime) = restored_accepted_integration_runtime {
            let (
                restored_lte_warmup_skips,
                restored_force_accept_cooldown,
                restored_livelock_streak,
                restored_livelock_last_restart_time,
                restored_accepted_interval_count,
                restored_damped_first_solver_call,
                restored_damped_status,
            ) = match restored_runtime {
                ValidatedAcceptedIntegrationRuntime::Exact(runtime) => {
                    lte_estimator
                        .restore_accepted_boundary_checkpoint(&runtime.lte, &solution)
                        .map_err(SimulationError::Circuit)?;
                    trap_order = runtime.next_trap_order;
                    next_trapezoid_step = runtime.next_trapezoid_step;
                    #[cfg(feature = "veriloga")]
                    carried_errors
                        .resume(&runtime.carried_errors, &circuit)
                        .map_err(SimulationError::Circuit)?;
                    if let Some(snapshot) = runtime.trapgear.as_ref() {
                        trapgear
                            .restore_snapshot(snapshot, &solution)
                            .map_err(SimulationError::Circuit)?;
                    }
                    xyce_static_history.clone_from(&runtime.xyce_static_residual);
                    xyce_direct_accepted_q.clone_from(&runtime.direct_dae_accepted_q);
                    xyce_direct_static_history.clone_from(&runtime.direct_dae_static_residual);
                    (
                        runtime.lte_warmup_skips,
                        runtime.force_accept_cooldown,
                        runtime.livelock_streak,
                        runtime.livelock_last_restart_time,
                        runtime.accepted_interval_count,
                        runtime.damped_first_solver_call,
                        runtime.damped_status.as_ref(),
                    )
                }
                ValidatedAcceptedIntegrationRuntime::RestartNormalized(runtime) => (
                    runtime.lte_warmup_skips,
                    runtime.force_accept_cooldown,
                    runtime.livelock_streak,
                    runtime.livelock_last_restart_time,
                    runtime.accepted_interval_count,
                    runtime.damped_first_solver_call,
                    runtime.damped_status.as_ref(),
                ),
            };
            lte_warmup_skips = restored_lte_warmup_skips;
            force_accept_cooldown = restored_force_accept_cooldown;
            livelock_streak = restored_livelock_streak;
            livelock_last_restart_t = restored_livelock_last_restart_time;
            accepted_interval_count = restored_accepted_interval_count;
            xyce_damped_first_solver_call = restored_damped_first_solver_call;
            if let Some(restored_status) = restored_damped_status {
                xyce_damped_status
                    .as_mut()
                    .ok_or_else(|| {
                        SimulationError::Circuit(
                            "validated checkpoint DampedNewton state has no live target solver"
                                .to_string(),
                        )
                    })?
                    .restore_accepted_boundary_checkpoint(restored_status)
                    .map_err(SimulationError::Circuit)?;
            }
        }

        // The t=0/resume-time scheduled capture must observe every accepted
        // controller, history, and solver-policy owner. Capturing earlier
        // would authenticate a partially initialized continuation phase.
        let fft_prefix = resume.and_then(TransientCheckpoint::fft_history);
        let mut fft_recorder = fft::HistoryRecorder::new(
            self,
            netlist,
            &result,
            resume_time,
            requested_stop,
            !scheduled_checkpoint_times.is_empty(),
            final_checkpoint_retention.is_retained(),
            fft_prefix,
        )?;
        // Authored restart schedules deliberately accept a point up to
        // 4 fs early. An exact interruption must first reach its stop.
        // Until then there is no scheduled image to take, even at t=0.
        let interrupting = checkpoint_stop.is_some();
        let schedule_at = |stopping: bool| {
            if interrupting && !stopping {
                &[][..]
            } else {
                scheduled_checkpoint_times
            }
        };
        let mut fft_history = fft::HistoryRecorder::accepted(
            &mut fft_recorder,
            &rows,
            &result,
            netlist,
            Self::scheduled_checkpoint_is_due(
                schedule_at(false),
                scheduled_checkpoint_cursor,
                resume_time,
            ),
            abort,
        )?;
        let runtime_resume_blockers =
            Self::exact_integration_runtime_resume_blockers(&circuit, accepted_interval_count);
        let damped_status_checkpoint = xyce_damped_status
            .as_ref()
            .map(|status| status.capture_accepted_boundary_checkpoint())
            .transpose()
            .map_err(SimulationError::Circuit)?;
        self.capture_scheduled_checkpoint_if_due(
            ScheduledCheckpointPoint {
                scheduled_times: schedule_at(false),
                cursor: &mut scheduled_checkpoint_cursor,
                checkpoint_netlist,
                accepted_time: resume_time,
                design_finished: abort
                    .model_control()
                    .is_some_and(|control| control.is_finished()),
            },
            ScheduledCheckpointIdentity {
                fingerprint,
                netlist_identity: &netlist_identity,
                restart_identity: &restart_identity,
                simulation_identity: &simulation_identity,
            },
            ScheduledCheckpointState {
                fft_history: fft_history.as_ref(),
                solution: &solution,
                published: published_row_is_not_restart_state.then(|| rows.published(&result)),
                circuit: &circuit,
                matrix: &matrix,
                startup_mode,
            },
            ScheduledCheckpointIntegration {
                integration_max_step: max_step,
                integration_continuation: Some(ProposedIntegrationContinuation {
                    next_step: timestep.dt(),
                    breakpoint_span_ceiling: xyce_breakpoint_span_ceiling.ceiling(),
                    controller_max_step: timestep.max_dt(),
                    analysis_first_step_pending,
                    xyce_breakpoint_restart_pending: xyce_lte_restart_first_step,
                }),
                integration_stop_time: tstop,
                pending_tline_arrivals: &pending_dynamic_tline_breakpoints,
                breakpoints: &breakpoints,
                floor_grid: veriloga_floor_grid,
                event_restart: resumed_event,
            },
            ScheduledCheckpointHistories {
                bsim3_history: &bsim3_history,
                bsim4_history: &bsim4_history,
                mosfet_history: &mosfet_history,
                jfet_history: &jfet_history,
                bjt_history: &bjt_history,
                diode_history: &diode_history,
                vbic_snapshot_cache: &vbic_snapshot_cache,
                accepted_integration_runtime_capture: AcceptedIntegrationRuntimeCapture {
                    linearized_startup: initial_solution_mode
                        == startup::InitialSolutionMode::LinearizedSeed,
                    lte_estimator: &lte_estimator,
                    next_trap_order: trap_order,
                    next_trapezoid_step,
                    carried_errors: &carried_errors,
                    trapgear: fixed_method.is_none().then(|| trapgear.capture_snapshot()),
                    xyce_static_residual: xyce_static_history.as_deref(),
                    direct_dae_accepted_q: xyce_direct_accepted_q.as_deref(),
                    direct_dae_static_residual: xyce_direct_static_history.as_deref(),
                    lte_warmup_skips,
                    force_accept_cooldown,
                    livelock_streak,
                    livelock_last_restart_time: livelock_last_restart_t,
                    accepted_interval_count,
                    damped_first_solver_call: xyce_damped_first_solver_call,
                    damped_status: damped_status_checkpoint,
                    retry_count,
                    xyce_step_failure_count,
                    stale_accept_count,
                    resume_blockers: &runtime_resume_blockers,
                },
            },
            ScheduledCheckpointSink {
                retained_result_values,
                retained_scheduled_checkpoint_values: &mut retained_scheduled_checkpoint_values,
                retained_scheduled_transport_bytes: &mut retained_scheduled_transport_bytes,
                captured: &mut scheduled_checkpoints,
                observer: checkpoint_observer,
            },
        )?;
        let b3soi_first_transient_handoff =
            accepted_interval_count == 0 && circuit.has_b3soi_devices();
        // Meyer capacitance halves the device-truncation walk found on the
        // candidate solution; valid only for the accept path of the same loop
        // pass (reset every attempt).
        let mut mosfet_caps_scratch: Vec<(Value, Value, Value)> = Vec::new();
        let mut mosfet_caps_valid;
        // Ordinary-capacitor candidate voltage/current pairs captured by the
        // required CKTterr walk and consumed only by the matching accept path.
        let mut capacitor_accepted_states_scratch: Vec<CapacitorAcceptedState> = Vec::new();
        let mut capacitor_accepted_states_valid;
        let shares_capacitor_truncation = Self::shares_capacitor_truncation(&circuit);
        let mut failed_voltage_conv: usize = 0;
        let mut failed_device_conv: usize = 0;
        let mut failed_residual_only: usize = 0;
        let mut rejected_attempt_nonlinear_state_scratch = None;
        let mut tstop = if abort
            .model_control()
            .is_some_and(|control| control.is_finished())
        {
            resume_time
        } else {
            tstop
        };
        let mut pending_model_finish = None;

        // Xyce makes the interval after every accepted, non-final breakpoint a
        // new OneStep integration epoch.  Its restart dump is written before
        // that next-loop initialization, so scheduled checkpoints must observe
        // the accepted pre-initialization state and the uninterrupted run must
        // re-seed only after capture.  Keep the operation here, next to the
        // acceptance paths, because it intentionally resets loop-local device
        // histories and OneStep caches without discarding physical device or
        // transmission-line state.
        macro_rules! reinitialize_xyce_breakpoint_histories {
            ($hit_breakpoint:expr, $analysis_final_step:expr) => {
                if numerical.timestep == TimestepPolicy::Xyce
                    && $hit_breakpoint
                    && !$analysis_final_step
                {
                    if physical_sources.is_some() {
                        Self::restart_physical_event_history(
                            &mut circuit,
                            &mut bjt_history,
                            &mut diode_history,
                        );
                    } else {
                        Self::reseed_reactive_histories_for_restart(
                            &mut circuit,
                            &solution,
                            0.0,
                            AcceptedJunctionHistoryRestart::Preserve,
                            TransientDeviceHistories {
                                bjt: &mut bjt_history,
                                jfet: &mut jfet_history,
                                diode: &mut diode_history,
                                mosfet: &mut mosfet_history,
                                vdmos: &mut vdmos_history,
                                b3soi: &mut b3soi_history,
                                bsim3: &mut bsim3_history,
                                bsim4: &mut bsim4_history,
                            },
                        )?;
                    }
                    vbic_snapshot_cache.fill(None);
                    xyce_static_history = None;
                    xyce_direct_static_history = None;
                    circuit.initialize_xyce_core_q_histories();
                    if let Some(accepted_q) = xyce_direct_accepted_q.as_mut() {
                        circuit
                            .initialize_direct_xyce_accepted_q(accepted_q)
                            .map_err(SimulationError::Circuit)?;
                    }
                }
            };
        }

        // Runs after every accepted point (all acceptance paths): counts both
        // runs a stalled stepper can be in — the floor-dt livelock streak and
        // the run of points a Verilog-A/AMS schedule has pinned at the minimum
        // — and performs the livelock restart when the first trips. A macro
        // rather than a helper because the restart touches a dozen loop locals
        // (histories, controller, estimator, order).
        macro_rules! accepted_point_guards {
            ($dt:expr, $schedule:expr) => {
                let schedule: AcceptedPointSchedule = $schedule;
                // The schedule exclusion below is there because the livelock
                // detector's premise — that the controller chose the floor and
                // its own LTE feedback pins it there — does not hold for a
                // point a discrete schedule set the width of. The ceiling is
                // `64 * delmin`, which under a millisecond maximum step is
                // 640 fs, so every picosecond-scale digital cadence sat under
                // it and failed as "numerically ill-conditioned" after 64
                // accepted points: the wrong diagnosis and the wrong subject,
                // because the circuit is fine and the module is the thing to
                // name. Such a point is not dropped, though — it is counted by
                // `sub_minimum_activation_check!` below whenever the clock
                // failed to move past the floor at it, so that every point one
                // guard stands aside from the other picks up.
                let livelock_candidate =
                    locked_grid.is_none() && $dt <= livelock_dt_ceiling && !schedule.paced;
                // Honouring an explicit maximum or a model's own bound is
                // progress, even at the integration floor: a width the deck
                // asked for is not a trapped controller, and neither count may
                // read it as one. Asked once for both, and only when one of
                // them is looking at this point, because it walks every
                // Verilog-A device.
                let below_requested_max = (livelock_candidate || schedule.held_at_floor) && {
                    let requested_max_dt = timestep.max_dt();
                    let requested_max_dt = circuit
                        .veriloga_timestep_bound()
                        .map_err(SimulationError::Circuit)?
                        .map_or(requested_max_dt, |bound| {
                            requested_max_dt.min(bound.max(timestep.hard_min_dt()))
                        });
                    requested_max_dt > $dt * (1.0 + 1e-12)
                };
                if locked_grid.is_none() {
                    if livelock_candidate && below_requested_max {
                        livelock_streak += 1;
                    } else {
                        livelock_streak = 0;
                    }
                    if livelock_streak >= LIVELOCK_STREAK_RESTART {
                        livelock_streak = 0;
                        if !livelock_restart!() {
                            // A zero-delay loop through a converter pins the
                            // stepper exactly this way, one landed crossing per
                            // point, and moves its boundary at every one of
                            // them: name the loop rather than the floor.
                            #[cfg(feature = "veriloga")]
                            if let Some(error) =
                                circuit.mixed_boundary_loop(LIVELOCK_STREAK_RESTART as u32)
                            {
                                return Err(error);
                            }
                            return Err(SimulationError::Circuit(format!(
                                "transient timestep pinned at the minimum near t={:.6e}s \
                                 (dt={:.3e}s, delmin={:.3e}s): integration restart did not \
                                 escape; the circuit is numerically ill-conditioned at this \
                                 operating point",
                                t,
                                $dt,
                                timestep.hard_min_dt()
                            )));
                        }
                    }
                }
                // A schedule the solver could resolve, on a point that did not
                // advance past the floor, is only the schedule's business when
                // the controller chose the width. Under a prescribed grid it
                // did not — every proposal is bypassed — so only a schedule
                // finer than the floor, which no grid can help with, is
                // counted there.
                sub_minimum_activation_check!(
                    schedule.schedule_within_floor,
                    schedule.held_at_floor
                        && below_requested_max
                        && (schedule.schedule_within_floor || locked_grid.is_none())
                );
            };
        }

        // Perform one breakpoint-style integration restart at `t`, unless
        // the previous restart happened within the spacing window (same
        // wall — restarting again cannot help). Returns whether it ran.
        macro_rules! livelock_restart {
            () => {{
                let same_wall =
                    livelock_last_restart_t.is_some_and(|prev| t - prev < livelock_restart_spacing);
                if same_wall {
                    false
                } else {
                    livelock_last_restart_t = Some(t);
                    Self::reseed_reactive_histories_for_restart(
                        &mut circuit,
                        &solution,
                        hinted_max_step,
                        AcceptedJunctionHistoryRestart::Reinitialize,
                        TransientDeviceHistories {
                            bjt: &mut bjt_history,
                            jfet: &mut jfet_history,
                            diode: &mut diode_history,
                            mosfet: &mut mosfet_history,
                            vdmos: &mut vdmos_history,
                            b3soi: &mut b3soi_history,
                            bsim3: &mut bsim3_history,
                            bsim4: &mut bsim4_history,
                        },
                    )?;
                    if lte_estimator.uses_accepted_solution_reference() {
                        lte_estimator.restart_history_from(&solution);
                    } else {
                        lte_estimator.restart_history();
                        lte_warmup_skips = 2;
                    }
                    xyce_lte_restart_first_step = lte_estimator.uses_accepted_solution_reference();
                    // The restart starts at `t` as a resumed run starts at
                    // its checkpoint.
                    let restart_dt = Self::ngspice_initial_timestep_from(
                        t,
                        breakpoints.next_after(t),
                        tstop,
                        tran_step_hint,
                        hinted_max_step,
                    );
                    timestep.force_step(restart_dt.max(timestep.preferred_min_dt()).min(max_step));
                    trap_order = order_after_restart;
                    restart_pending = true;
                    log::warn!(
                        "Transient stall at t={:.6e}s: integration restarted \
                         (histories re-seeded, dt -> {:.3e})",
                        t,
                        timestep.dt()
                    );
                    true
                }
            }};
        }

        // Runs after every accepted point, inside `accepted_point_guards!`:
        // counts the run of consecutive accepted points a Verilog-A/AMS
        // schedule has pinned at the solver's own minimum.
        //
        // Two readings of the same run, because there are two ways into it and
        // they have different subjects. A schedule at or finer than the floor
        // is the module's own doing and is named as such. A schedule the
        // solver *could* resolve, on a point that still failed to advance past
        // the floor, is an analog stall with a module waiting on it — the
        // circuit is then a candidate too, and the message says so.
        //
        // The report names the module while the run is still going; the
        // refusal ends it with the same name, the floor, the count, the lever
        // the floor is derived from, and how many more points reaching the
        // requested interval would take at this rate.
        macro_rules! sub_minimum_activation_check {
            ($schedule_within_floor:expr, $sub_minimum:expr) => {
                sub_minimum_activation_streak = sub_minimum_activation_streak_after(
                    sub_minimum_activation_streak,
                    $sub_minimum,
                );
                if sub_minimum_activation_streak == SUB_MINIMUM_ACTIVATION_REPORT
                    || sub_minimum_activation_streak >= SUB_MINIMUM_ACTIVATION_REFUSE
                {
                    let floor = timestep.hard_min_dt();
                    let activation = circuit.veriloga_scheduled_activation(t);
                    let element = activation
                        .and_then(|(instance, _)| instance)
                        .map(|owner| owner.name().to_owned());
                    let subject = activation
                        .and_then(|(instance, _)| instance)
                        .map_or_else(
                            || match circuit.mixed_digital_instance_names().as_slice() {
                                [] => "A Verilog-A/AMS schedule".to_string(),
                                names => format!(
                                    "A Verilog-A/AMS schedule of instance {}",
                                    names
                                        .iter()
                                        .map(|name| format!("'{name}'"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                            },
                            // The noun travels with the name: a code model on
                            // a shared event net and a generated device queue
                            // activations the stepper lands exactly as a mixed
                            // instance does, and each is named as what it is.
                            |instance| instance.subject(),
                        );
                    let next_activation = activation.map_or(t, |(_, target)| target);
                    // The floor is `1e-11` of the step ceiling, which is the
                    // requested maximum timestep or `tstop`, whichever is
                    // shorter, so this guard is reached only in a long run and
                    // the ceiling is the lever that moves the floor. It goes
                    // first, as the value the floor came from: a requested
                    // maximum longer than `tstop` is not that value, and
                    // naming it would point at a setting that does nothing.
                    // The module's own delay and the interval follow.
                    let levers = format!(
                        "Reduce the maximum timestep, tmax={:.3e}s here, which the minimum is \
                         derived from (delmin = 1e-11 x tmax, where tmax is the requested \
                         maximum or tstop, whichever is shorter); widen the instance's finest \
                         scheduled delay past the resulting minimum; or shorten the analysis \
                         interval",
                        hinted_max_step
                    );
                    // A lower bound, not the count: a point that snapped back
                    // to a digital tick realized one tick, not one minimum
                    // step, so the run can need several times this many.
                    let remaining = ((tstop - t) / floor).max(0.0);
                    if sub_minimum_activation_streak >= SUB_MINIMUM_ACTIVATION_REFUSE {
                        return Err(SimulationError::Circuit(if $schedule_within_floor {
                            format!(
                                "{} has scheduled {} consecutive activations at or closer \
                                 together than the transient solver's minimum timestep \
                                 {:.3e}s (near t={:.6e}s, next activation {:.6e}s): every \
                                 accepted point advances by at most that minimum, so reaching \
                                 tstop={:.3e}s would take at least {:.3e} more of them. {}",
                                subject,
                                sub_minimum_activation_streak,
                                floor,
                                t,
                                next_activation,
                                tstop,
                                remaining,
                                levers
                            )
                        } else {
                            format!(
                                "the transient stepper was held at its minimum timestep \
                                 {:.3e}s for {} consecutive accepted points near t={:.6e}s \
                                 while {} kept an activation within 64x that minimum (next \
                                 activation {:.6e}s): reaching tstop={:.3e}s would take at \
                                 least {:.3e} more points at this rate, and the circuit may be \
                                 ill-conditioned at this operating point. {}",
                                floor,
                                sub_minimum_activation_streak,
                                t,
                                subject,
                                next_activation,
                                tstop,
                                remaining,
                                levers
                            )
                        }));
                    }
                    let stated = if $schedule_within_floor {
                        crate::log_scope::warn_line!(
                            "{} has held the transient stepper at its minimum timestep {:.3e}s \
                             for {} consecutive accepted points near t={:.6e}s (next \
                             activation {:.6e}s): the schedule is at or finer than the analog \
                             side can resolve, so the run advances one minimum step per point",
                            subject,
                            floor,
                            sub_minimum_activation_streak,
                            t,
                            next_activation
                        )
                    } else {
                        crate::log_scope::warn_line!(
                            "the transient stepper has been held at its minimum timestep \
                             {:.3e}s for {} consecutive accepted points near t={:.6e}s while \
                             {} kept an activation within 64x that minimum (next activation \
                             {:.6e}s): the schedule is resolvable, so the analog side is what \
                             is not advancing",
                            floor,
                            sub_minimum_activation_streak,
                            t,
                            subject,
                            next_activation
                        )
                    };
                    crate::notice::record(
                        crate::notice::EngineNotice::TimestepFloor(
                            crate::notice::TimestepFloor {
                                element,
                                floor,
                                time: t,
                            },
                        ),
                        stated,
                    );
                }
            };
        }

        // The rollback image the merit globalization base restores from,
        // held across steps rather than per step.
        //
        // `capture_transient_merit_rollback` refreshes this buffer in place when
        // it already holds one and takes a fresh whole-circuit device image when
        // it does not, so declaring it inside the loop below bought one image per
        // step: 120 of them on the pinned 72-NAND deck that
        // `engine::xspice_settle_ratchet` measures, against the 38 that deck's
        // real rollback work needs.
        //
        // Carrying it across steps cannot leak the previous step's device state
        // into this one. Its only reader is the merit-backtrack arm, and that arm
        // is gated on `last_stamped_merit`, which stays per-step and starts at
        // infinity: `step_needs_globalization` returns false for a non-finite
        // previous merit and the Xyce-core arm tests `is_finite()` directly, so
        // neither can fire before this step assigns it -- and every one of the
        // four assignments that makes it finite is immediately followed by a
        // capture, which refreshes the buffer from the circuit as it stands now.
        let mut last_stamped_rollback: Option<TransientMeritRollback> = None;
        // Model membership is fixed, including after checkpoint restoration.
        // Ordinary zero-PTF circuits need no per-attempt phase-history scan.
        let has_bjt_delay_history = bjt_history.phase.iter().any(Option::is_some);
        let has_exact_transient_history = has_bjt_delay_history
            || bjt_history.weil_phase.iter().any(Option::is_some)
            || has_line_events;
        // A smooth native linear solve can test a proposed interval for
        // charge/flux truncation before deciding whether it crosses a
        // requested checkpoint. Keep external models and event histories
        // inside the interruption even during trial evaluations.
        let probe_checkpoint_truncation = interrupting
            && adaptive_storage
            && native_storage
            && is_strictly_linear_transient
            && !has_exact_transient_history
            && !circuit.has_xspice_devices()
            && !circuit.has_any_veriloga_devices()
            && !circuit.has_event_driven_boundaries();

        // Adaptive integration may legitimately take far more attempts than
        // `TSTOP / DELMAX`: rejected local trials and accepted steps below the
        // ceiling are numerical work, not retained results. Termination is
        // governed by the per-point retry/minimum-step/livelock policies,
        // cooperative abort, and the explicit analysis/result resource limits.
        //
        // The starting point is accepted state too, so a capture requested at
        // the run's first time is taken here.
        if let Some(capture) = state_capture
            && capture.offer(
                t,
                &circuit,
                &solution,
                &matrix,
                (None, breakpoints.merge_tolerance()),
            )?
        {
            tstop = t;
        }
        if let Some(monitor) = steady.as_mut() {
            monitor.land_within(breakpoints.merge_tolerance());
            let step = monitor.start(t, &solution);
            if steady_state::apply(
                step,
                (t, tstop),
                &mut breakpoints,
                &mut rows,
                &mut result,
                &mut retained_result_values,
            )? {
                tstop = t;
            }
        }
        if let Some(meter) = energy.as_mut() {
            meter.start(
                t,
                &mut circuit,
                &solution,
                TransientSampleSources {
                    source_side: restart_source_side,
                    mosfet_history: &mosfet_history,
                    jfet_history: &jfet_history,
                    bjt_history: &bjt_history,
                    diode_history: &diode_history,
                    charges: ChargeHistories {
                        vdmos: &vdmos_history,
                        b3soi: &b3soi_history,
                        bsim3: &bsim3_history,
                        bsim4: &bsim4_history,
                    },
                },
            )?;
        }
        // The run starts integrating: the sink begins with every signal the
        // set-up named and takes row 0.
        if let Some(events) = sink_events.as_mut() {
            events.declare_recorded(&mut rows, &result)?;
        }
        rows.start()?;
        let row_sources = RowSources::new(
            rows.layout(),
            &circuit,
            &derived_branch_currents,
            solution.len(),
        )?;
        let samples_observed = abort.observes_transient_samples();
        // The network load serves no circuit with event nets, so its points
        // have none to publish.
        let points_publish_events = record_xspice_event_traces && network_load.is_none();
        // The row of an accepted point: its values, then what the run keeps
        // and hands on once they are written.
        macro_rules! record_accepted_row {
            ($circuit:expr, $solution:expr, $time:expr, $dt:expr, $sources:expr) => {
                retained_result_values =
                    retained_result_values.saturating_add(self.record_transient_solution_sample(
                        &mut result,
                        &mut rows,
                        $circuit,
                        TransientSample {
                            solution: $solution,
                            num_nodes,
                            time: $time,
                            step_size: $dt,
                        },
                        $sources,
                        TransientCaptureRequest {
                            row_sources: &row_sources,
                            current_limits: &current_limits,
                            record_device_op_traces,
                            saved_device_ops,
                            capture: &capture_plan,
                            integral_trace,
                            waves: wave_outputs.as_ref(),
                        },
                    )?)
            };
        }
        macro_rules! commit_accepted_row {
            ($circuit:expr, $time:expr) => {
                if points_publish_events || samples_observed {
                    retained_result_values = self.commit_accepted_transient_point(
                        &mut result,
                        &rows,
                        $circuit,
                        $time,
                        TransientEventCapture {
                            changes: &mut event_changes,
                            points: &mut event_trace_points,
                            record_traces: points_publish_events,
                            digital_snapshot: &mut digital_snapshot,
                            digital_event_codes: &mut digital_event_codes,
                            real_snapshot: &mut real_snapshot,
                            digital_trace_indices: &mut digital_trace_indices,
                            real_trace_indices: &mut real_trace_indices,
                            retained_event_nodes: &capture_plan.event_nodes,
                            sample_buses: &sample_buses,
                            hdl_variables: &mut hdl_variables,
                        },
                        retained_result_values,
                        abort,
                    )?;
                } else {
                    // Nothing hears of the point: what is left is the check.
                    self.ensure_transient_result_limits(retained_result_values)?;
                }
                if let Some(events) = sink_events.as_mut() {
                    events.gathered(&mut rows, &mut result, &mut retained_result_values)?;
                }
            };
        }
        if let Some(load) = network_load.as_mut() {
            load.allow_kept_factors(
                enforce_device_convergence
                    && circuit.has_nonlinear_devices()
                    && circuit.mosfets.is_empty()
                    && self.config.spice_dialect != SpiceDialect::Xyce
                    && locked_grid.is_none()
                    && !prefer_dense_solver,
            );
        }
        // What a step's special cases need and this run does not have.
        let mut quiet_steps = fixed_method
            .filter(|method| {
                matches!(
                    method,
                    IntegrationMethod::Trapezoidal | IntegrationMethod::Gear2
                ) && network_load.is_some()
                    && circuit.mosfets.is_empty()
                    && circuit.coupled_inductor_pairs.is_empty()
                    && native_predictor_local
                    && locked_grid.is_none()
                    && model_min_dt == 0.0
                    && initial_solution_mode != startup::InitialSolutionMode::LinearizedSeed
                    && !prefer_dense_solver
                    && !keep_voltage_estimator
                    && !has_exact_transient_history
                    && physical_sources.is_none()
                    && transient_noise.is_none()
                    && circuit.transient_device_noise().is_none()
                    && current_limits.is_empty()
                    && energy.is_none()
                    && steady.is_none()
                    && fft_recorder.is_none()
                    && state_capture.is_none()
            })
            .map(|method| {
                let trapezoidal = method == IntegrationMethod::Trapezoidal;
                QuietSteps::new(
                    QuietRun {
                        method,
                        trapezoidal: modified_trapezoidal_coefficients,
                        tolerances: NgspiceTruncationTolerances {
                            reltol: transient_lte_reltol,
                            current_abstol: self.current_abstol(),
                            charge_abstol: self.charge_abstol(),
                            trtol: self.transient_trtol(),
                        },
                        interpolation: storage_interpolation_relative
                            .filter(|_| trapezoidal)
                            .map(|relative| (relative, transient_lte_abstol)),
                        hinted_max_step,
                        policy_min_dt,
                        practical_min_dt: practical_min,
                        source_ramp_tracking_delta,
                        nonlinear_source_ramp_cap_enabled,
                        watched_dt: livelock_dt_ceiling,
                        linear: is_strictly_linear_transient,
                        solved_at_once: is_strictly_linear_transient && !uses_inductor_correction,
                        current_abstol: self.current_abstol(),
                        enforce_device_convergence,
                    },
                    nonlinear_terminal_solution_indices.clone(),
                )
            });

        let stop_if_aborted = |step_attempts: usize, time: Value, tstop: Value| {
            if tstop > 0.0 {
                abort.observe_progress((time / tstop).clamp(0.0, 1.0));
            }
            if abort.is_aborted() {
                log::info!(
                    "Transient simulation aborted at t={:.3e}s ({:.1}% complete, {} step attempts)",
                    time,
                    (time / tstop) * 100.0,
                    step_attempts
                );
                return Err(SimulationError::Aborted);
            }
            Ok(())
        };

        // A caller's sink out of disk or memory ends the run at the accepted point whose row it
        // refused, before another step or event is taken.
        while !rows.stopped() && !transient_horizon_reached(numerical.timestep, t, tstop) {
            if let (Some(quiet), Some(load)) = (quiet_steps.as_mut(), network_load.as_mut())
                && trap_order == 2
                && retry_count == 0
                && !analysis_first_step_pending
                && !(resume_is_restart_normalized && rows.points() == 1)
                && lte_warmup_skips == 0
                && !restart_pending
                && !merit_retry_pending
                && force_accept_cooldown == 0
                && next_trapezoid_step == TrapezoidStep::Plain
            {
                let taken = quiet.take(
                    self,
                    QuietState {
                        device_steps: &device_steps,
                        circuit: &mut circuit,
                        matrix: &mut matrix,
                        load,
                        histories: TransientDeviceHistories {
                            bjt: &mut bjt_history,
                            jfet: &mut jfet_history,
                            diode: &mut diode_history,
                            mosfet: &mut mosfet_history,
                            vdmos: &mut vdmos_history,
                            b3soi: &mut b3soi_history,
                            bsim3: &mut bsim3_history,
                            bsim4: &mut bsim4_history,
                        },
                        breakpoints: &mut breakpoints,
                        timestep: &mut timestep,
                        lte_estimator: &mut lte_estimator,
                        time: &mut t,
                        solution: &mut solution,
                        candidate: &mut new_solution,
                        solved: &mut linear_solution,
                        correction_rhs: &mut correction_rhs,
                        capacitor_states: &mut capacitor_accepted_states_scratch,
                        conduction_changes: conduction_changes.as_mut(),
                        step_attempts: &mut total_step_attempts,
                        retries: &mut retry_count,
                        accepted_intervals: &mut accepted_interval_count,
                    },
                    tstop,
                    |time| {
                        Self::scheduled_checkpoint_is_due(
                            scheduled_checkpoint_times,
                            scheduled_checkpoint_cursor,
                            time,
                        )
                    },
                    |step_attempts, time, dt| {
                        if step_attempts.is_multiple_of(ABORT_CHECK_INTERVAL) {
                            log_progress(&mut last_progress_log, step_attempts, (time, tstop), dt);
                            stop_if_aborted(step_attempts, time, tstop)?;
                        }
                        Ok(())
                    },
                    |point: QuietPoint<'_, '_>| {
                        record_accepted_row!(
                            point.circuit,
                            point.solution,
                            point.time,
                            point.dt,
                            point.histories.sample_sources(SourceTimeSide::Published)
                        );
                        commit_accepted_row!(point.circuit, point.time);
                        Ok(!rows.stopped())
                    },
                )?;
                if taken > 0 {
                    published_row_is_not_restart_state = false;
                    stale_accept_count = 0;
                    livelock_streak = 0;
                    sub_minimum_activation_streak = 0;
                    total_quiet_steps += taken;
                }
                if rows.stopped() {
                    break;
                }
            }
            let attempt_top_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            mosfet_caps_valid = false;
            capacitor_accepted_states_valid = false;
            if numerical.timestep == TimestepPolicy::Xyce {
                // Xyce 7.10 updates its machine-precision recovery floor from
                // the current accepted time before every transient advance.
                // Stiff state devices can legitimately require steps far below
                // ngspice's max-step-derived `delmin` while crossing a narrow
                // physical boundary layer.
                // It spans ten machine epsilons of the clock, so it is never
                // below the clock's resolution either.
                policy_min_dt = xyce_hard_min_timestep(t);
                timestep.set_hard_min_dt(policy_min_dt.max(model_min_dt));
                // Xyce's floor moves with the clock, so the scheduler's copy
                // of it, and the mixed modules', move with every accepted
                // point.
                circuit.set_analog_step_floor(timestep.hard_min_dt());
                breakpoints.set_step_floor(timestep.hard_min_dt());
            }
            if source_rules.dialect == SpiceDialect::Xyce {
                // Xyce PULSE endpoint snapping is a source convention even
                // when a different controller selects the accepted times.
                let breakpoint_tolerance = 2.0 * xyce_hard_min_timestep(t);
                circuit
                    .voltage_sources
                    .set_xyce_breakpoint_tolerance(breakpoint_tolerance);
                circuit
                    .current_sources
                    .set_xyce_breakpoint_tolerance(breakpoint_tolerance);
            }
            publish_code_model_coincidence(&mut circuit, &breakpoints);
            if let Some(target) = pending_veriloga_event_time {
                let event_dt = target - t;
                if !target.is_finite() || target <= t || !event_dt.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "Verilog-A event target {target} is not strictly after accepted transient time {t}"
                    )));
                }
                // A hard minimum that moved with the clock (Xyce) or a target
                // refined into the unresolvable window since it was scheduled
                // re-lands here, on the same contract
                // `landed_veriloga_event_time` documents.
                if event_dt < timestep.hard_min_dt() {
                    pending_veriloga_event_time = Some(landed_veriloga_event_time(
                        &mut veriloga_floor_grid,
                        target,
                        t,
                        timestep.hard_min_dt(),
                        tstop,
                    )?);
                }
            }
            // Rough or unknown transport arrivals are mandatory clocks. Source
            // breakpoint tolerances do not own them.
            let next_phase_arrival = |after: Value| -> Result<Option<Value>, SimulationError> {
                if !has_bjt_delay_history {
                    return Ok(None);
                }
                Ok(bjt::arrival::next(
                    &circuit,
                    &bjt_history,
                    t,
                    after,
                    tstop,
                    self.config.integration_method,
                    abort,
                )?
                .map(|arrival| arrival.time))
            };
            let next_source_event = |after: Value| {
                physical_sources
                    .as_ref()
                    .map(|sources| sources.next_after(after, tstop))
                    .transpose()
                    .map(Option::flatten)
            };
            let next_line_arrival = |after: Value| -> Result<Option<Value>, SimulationError> {
                let mut earliest: Option<Value> = None;
                if has_line_events {
                    for line in &circuit.tlines {
                        if abort.is_aborted() {
                            return Err(SimulationError::Aborted);
                        }
                        if let Some(arrival) = line
                            .next_history_event_arrival_after(after)
                            .map_err(SimulationError::Circuit)?
                            .filter(|time| *time <= tstop)
                        {
                            earliest = Some(earliest.map_or(arrival, |old| old.min(arrival)));
                        }
                    }
                }
                Ok(earliest)
            };
            let phase_arrival = next_phase_arrival(t)?;
            let physical_landing = next_source_event(t)?
                .into_iter()
                .chain(phase_arrival)
                .chain(next_line_arrival(t)?)
                .reduce(Value::min)
                .map(|earliest| {
                    physical_event_landing(
                        earliest,
                        t,
                        &mut veriloga_floor_grid,
                        timestep.hard_min_dt(),
                        tstop,
                        |after| {
                            Ok(next_source_event(after)?
                                .into_iter()
                                .chain(next_phase_arrival(after)?)
                                .chain(next_line_arrival(after)?)
                                .reduce(Value::min))
                        },
                    )
                })
                .transpose()?;
            let physical_event_time = physical_landing.map(|landing| landing.time);
            // A model event inside the run is that instant too. Stopping on it
            // would leave the clocks before it behind the accepted point.
            if let Some(landing) = physical_landing
                && pending_veriloga_event_time
                    .is_some_and(|event| (landing.from..landing.time).contains(&event))
            {
                pending_veriloga_event_time = Some(landing.time);
            }
            let pending_exact_event_time = pending_veriloga_event_time
                .into_iter()
                .chain(physical_event_time)
                .reduce(Value::min);
            log_progress(
                &mut last_progress_log,
                total_step_attempts,
                (t, tstop),
                timestep.dt(),
            );

            // Abort check every few step attempts for minimal overhead.
            if total_step_attempts.is_multiple_of(ABORT_CHECK_INTERVAL) {
                stop_if_aborted(total_step_attempts, t, tstop)?;
            }

            total_step_attempts = total_step_attempts.saturating_add(1);
            if locked_grid.is_none() {
                let span_ceiling = xyce_breakpoint_span_ceiling.ceiling();
                timestep.set_max_dt(
                    device_steps
                        .limit(&circuit, t, hinted_max_step)
                        .min(span_ceiling.unwrap_or(Value::INFINITY)),
                );
            }
            // Preserve the timestep policy's tolerance for rounded locked-grid times.
            // A model's larger integration floor must not silently consume
            // additional targets: an unsupported interval still needs refusal.
            if let Some(grid) = locked_grid.as_ref() {
                while grid.get(locked_cursor).is_some_and(|&target| {
                    target <= t || (!has_exact_transient_history && target - t < policy_min_dt)
                }) {
                    locked_cursor += 1;
                }
            }
            let mut locked_step_lands_on_grid = locked_grid.is_some();
            // A recorded interval is the one the producing run used to reach
            // `grid[cursor]` from its own previous accepted point, so replaying
            // it is only sound while this run stands where that interval
            // started. For an interior target that is `grid[cursor - 1] == t`.
            // At cursor zero there is no previous target to compare against,
            // and the run's start is not required to be the point the first
            // recorded interval started from: a resume begins at the checkpoint
            // time, which is the literal stop time of the first segment and
            // need not be a grid point at all. Ask the geometric question
            // instead — does the recorded interval land on the target from
            // here — so an off-grid seam falls back to the real gap rather than
            // integrating over the reference run's wider one and relabelling
            // the result to the target's time.
            let locked_schedule_aligned = locked_grid
                .as_ref()
                .zip(locked_step_sizes.as_ref())
                .is_some_and(|(grid, steps)| match locked_cursor.checked_sub(1) {
                    Some(previous) => grid
                        .get(previous)
                        .is_some_and(|&previous_target| previous_target == t),
                    None => grid.first().zip(steps.first()).is_some_and(
                        |(&first_target, &scheduled_dt)| {
                            let reached = t + scheduled_dt;
                            let scale = reached
                                .abs()
                                .max(first_target.abs())
                                .max(Value::MIN_POSITIVE);
                            (reached - first_target).abs() <= 64.0 * Value::EPSILON * scale
                        },
                    ),
                });
            // A locked step the longest step cut short of its target ends a
            // fixed interval after its start, and moves with it.
            let mut locked_cut_end = None;
            let (mut dt, mut at_breakpoint) = match locked_grid.as_ref() {
                Some(grid) => {
                    let Some(&target) = grid.get(locked_cursor) else {
                        break;
                    };
                    let tolerance = ((target - t).abs() * 1.0e-12).max(1.0e-18);
                    let mut step_target = circuit
                        .next_xspice_activation()
                        .map(crate::circuit::Activation::seconds)
                        .filter(|event_time| {
                            *event_time > t + tolerance && *event_time < target - tolerance
                        })
                        .unwrap_or(target);
                    if let Some(breakpoint) = breakpoints
                        .next_after(t)
                        .filter(|breakpoint| *breakpoint < target - tolerance)
                    {
                        step_target = step_target.min(breakpoint);
                    }
                    // The step from a landing short of a switch's crossing
                    // restarts integration a tenth of the way to its target.
                    if let Some(restart) = switch_crossings.restart_target(t, step_target) {
                        step_target = restart;
                    }
                    // The cut is taken as found: the search keeps it inside
                    // the bracket it was found in, and a tolerance wider than
                    // the bracket would refuse it and solve the same step
                    // again.
                    if let Some(split) = switch_crossings
                        .target(t)
                        .filter(|split| *split < step_target)
                    {
                        step_target = split;
                    }
                    // Whether `hinted_max_step` may subdivide the interval
                    // depends on which of the two locking contracts is in
                    // force, and they are told apart by whether the caller
                    // supplied recorded step sizes.
                    //
                    // *With* step sizes the grid is a bit-exact replay of a
                    // producing run's accepted-step sequence, and that
                    // sequence is the contract. Subdividing it diverges any
                    // device whose state is a function of the sequence rather
                    // than of time alone: the generic switch reads its
                    // hysteresis band from the store vector two accepted
                    // points back, so extra points between two reference
                    // samples silently pick the wrong band.
                    //
                    // *Without* them the caller knows only the times -- an
                    // ngspice `.out` table records where the reference landed,
                    // not the accepted intervals it chose, and its adaptive
                    // axis is coarse wherever it judged the waveform slow.
                    // Landing on every target is still required; how the
                    // integrator gets there is its own business, and refusing
                    // to sub-step means one trapezoidal step across whatever
                    // gap the reference happened to leave. On `mosamp.cir`
                    // that is a 65 ns step through an amplifier slew, and the
                    // truncation error shows up as a ~0.6 ns phase lead.
                    if locked_step_sizes.is_none()
                        && hinted_max_step.is_finite()
                        && hinted_max_step > 0.0
                    {
                        let reach = t + hinted_max_step;
                        if reach < step_target {
                            locked_cut_end = Some(reach);
                        }
                        step_target = step_target.min(reach);
                    }
                    locked_step_lands_on_grid = if has_exact_transient_history {
                        step_target == target
                    } else {
                        (step_target - target).abs() <= tolerance
                    };
                    let mut locked_dt = step_target - t;
                    if locked_schedule_aligned
                        && locked_step_lands_on_grid
                        && let Some(&scheduled_dt) = locked_step_sizes
                            .as_ref()
                            .and_then(|steps| steps.get(locked_cursor))
                        && scheduled_dt.is_finite()
                        && scheduled_dt > 0.0
                    {
                        // A result carries the exact accepted interval used by
                        // its producing run. Prefer it over subtraction of
                        // rounded absolute timestamps so replay preserves the
                        // original integration coefficients bit-for-bit.
                        locked_dt = scheduled_dt;
                    }
                    (
                        locked_dt,
                        segment_from_image && breakpoints.at_breakpoint(step_target),
                    )
                }
                None => breakpoints.limit_step(t, timestep.dt()),
            };
            let remaining = tstop - t;
            // Repeated additions of the minimum interval can leave the final
            // gap a few ulps short of that same interval. Keep its supported
            // coefficients and canonical stop time instead of manufacturing
            // a subminimum step. Locked replay and genuine short gaps retain
            // their exact intervals and the model's normal refusal.
            let endpoint_roundoff = 64.0 * Value::EPSILON * t.abs().max(tstop.abs());
            dt = if locked_grid.is_none()
                && (dt >= model_min_dt || dt == remaining)
                && remaining < model_min_dt
                && model_min_dt - remaining <= endpoint_roundoff
            {
                model_min_dt
            } else {
                dt.min(remaining)
            };
            // Preserve the proposal before event landing, interval fitting,
            // and source bias change it. Restart recovery keeps that intent
            // only when the final candidate actually lands an event.
            let proposal_before_event_cut = timestep.dt().max(dt);
            // A Verilog-A event short of the next breakpoint is a landing the
            // stepper owns, and equalizing the steps before that breakpoint
            // must not take it away. The device bounds the proposal to end on
            // its event; equalization halved it whenever the breakpoint lay
            // less than 1.9 proposals ahead, so every step fell short of the
            // event, the next proposal was bounded to the event again, and the
            // run crept up on the breakpoint until it was close enough to be
            // snapped onto it, past an event that then never fired.
            let device_event_within_proposal = |target: Value| {
                locked_grid.is_none()
                    && pending_veriloga_event_time == Some(target)
                    && target - t <= timestep.dt()
                    && breakpoints.next_after(t).is_none_or(|next| target < next)
            };
            // A breakpoint less than one floor before a discrete activation is
            // the activation's instant computed another way: a PULSE corner a
            // few ulps short of the tick image a coupled code-model event is
            // keyed on. `accepted_veriloga_event_time` lands such a run on its
            // latest member, so a step cut at the breakpoint is carried on to
            // the activation and the breakpoint is solved there with it.
            // Stopping on the breakpoint left the activation a sliver no step
            // could cross, landed one floor late. An analog model's event is
            // carried the same way, whether or not an activation joins it: a
            // `transition` an HDL edge starts ends at a float sum an ulp past
            // the tick image where a code model driven by the same edge
            // breakpoints its own output, such as the end of a dac_bridge ramp
            // as long as the transition. Stopped on the image, the end landed
            // one floor later and the step after it regrew from the floor.
            //
            // A transmission-line arrival is carried the same way. The schedule
            // propagates a source corner through the delay by rounded addition
            // (`25n + 10n` is 3.4999999999999996e-8) while the line owns the
            // arrival exactly (3.5000000000000002e-8). Stopped on the
            // breakpoint, every step left the arrival a tail under the floor
            // and the approach fit halved it again, creeping onto the arrival.
            let breakpoint_before_activation = |target: Value| {
                let carried = pending_veriloga_event_time == Some(target)
                    || physical_event_time == Some(target);
                locked_grid.is_none()
                    && carried
                    && breakpoints.next_after(t).is_some_and(|breakpoint| {
                        breakpoint - t <= dt
                            && crate::numerics::integration::coincides_before(
                                breakpoint,
                                target,
                                timestep.hard_min_dt(),
                            )
                    })
            };
            let mut exact_device_event_time = None;
            if let Some(target) = pending_exact_event_time
                && target > t
                && target <= tstop
                && (target - t <= dt
                    || device_event_within_proposal(target)
                    || breakpoint_before_activation(target))
            {
                dt = target - t;
                exact_device_event_time = Some(target);
                at_breakpoint = true;
                locked_step_lands_on_grid = locked_grid
                    .as_ref()
                    .and_then(|grid| grid.get(locked_cursor))
                    .is_some_and(|grid_target| *grid_target == target);
            }
            let mut locked_replay_hidden_attempt = false;
            let locked_contraction_replay = locked_grid.as_ref().is_some_and(|grid| {
                Self::requires_locked_grid_order_restart(
                    numerical.timestep,
                    grid,
                    locked_cursor,
                    false,
                )
            });
            if locked_grid.is_some()
                && pending_veriloga_event_time.is_none()
                && phase_arrival.is_none_or(|arrival| {
                    canonical_transient_step_time(
                        t,
                        timestep.dt().min(max_step).min(tstop - t),
                        tstop,
                    ) < arrival
                })
                && (retry_count > 0 || locked_contraction_replay)
                && let (Some(grid), Some(steps)) =
                    (locked_grid.as_ref(), locked_step_sizes.as_ref())
                && let (Some(&target), Some(&scheduled_dt)) =
                    (grid.get(locked_cursor), steps.get(locked_cursor))
                && !breakpoints.at_breakpoint(target)
                && !circuit
                    .next_xspice_activation()
                    .map(crate::circuit::Activation::seconds)
                    .is_some_and(|event_time| {
                        let tolerance = (target.abs() * 1.0e-12).max(1.0e-18);
                        (event_time - target).abs() <= tolerance
                    })
                && scheduled_dt.is_finite()
                && scheduled_dt > 0.0
                && timestep.dt() > scheduled_dt * (1.0 + 1.0e-12)
            {
                // A paired reference grid records accepted intervals, not the
                // adaptive candidates rejected before them. When the current
                // controller proposal exceeds a non-breakpoint reference
                // interval, replay that proposal as a hidden trial so the
                // nonlinear rollback and predictor history follow the
                // producing run before landing on the prescribed target.
                dt = timestep.dt().min(max_step).min(tstop - t);
                locked_replay_hidden_attempt = dt > scheduled_dt;
            }
            // A retained phase history cannot be solved at an approximate
            // endpoint and then renamed to a recorded grid clock on acceptance.
            let exact_grid_time = if has_exact_transient_history
                && locked_step_lands_on_grid
                && !locked_replay_hidden_attempt
            {
                locked_grid
                    .as_ref()
                    .and_then(|grid| grid.get(locked_cursor))
                    .copied()
                    .filter(|target| *target <= tstop)
            } else {
                None
            };
            let mut candidate_step_time = canonical_transient_step_time_with_device_event(
                t,
                dt,
                tstop,
                exact_device_event_time.or(exact_grid_time),
            );
            if locked_grid.is_none() {
                let biased_dt = Self::source_biased_step(
                    &circuit,
                    (t, candidate_step_time),
                    dt,
                    tstop - t,
                    at_breakpoint,
                    source_ramp_tracking_delta,
                    StepBiasFloors {
                        practical_min_dt: practical_min,
                        preferred_min_dt: timestep.preferred_min_dt(),
                        recovery_cap_enabled: Self::should_apply_active_source_recovery_cap(
                            force_accept_cooldown,
                        ),
                        nonlinear_source_ramp_cap_enabled,
                    },
                );
                if biased_dt + 1e-30 < dt {
                    dt = biased_dt;
                    exact_device_event_time = None;
                    candidate_step_time = canonical_transient_step_time(t, dt, tstop);
                    at_breakpoint = breakpoints.at_breakpoint(candidate_step_time);
                }
            }
            if locked_grid.is_none() && (model_min_dt > 0.0 || phase_arrival.is_some()) {
                // A step already landing on an event is fitted to it. Only a
                // step carried past a breakpoint onto the activation it
                // coincides with (`breakpoint_before_activation`) has a
                // breakpoint before its event, and fitted to that breakpoint
                // it stopped there, a floor short of the activation again.
                let target = exact_device_event_time.unwrap_or_else(|| {
                    breakpoints
                        .next_after(t)
                        .into_iter()
                        .chain(pending_exact_event_time)
                        .filter(|target| *target > t)
                        .fold(tstop, Value::min)
                });
                let candidate_maximum = circuit
                    .veriloga_timestep_bound()
                    .map_err(SimulationError::Circuit)?
                    .map_or(timestep.max_dt(), |bound| {
                        reconciled_model_bound(
                            t,
                            bound,
                            pending_veriloga_event_time,
                            timestep.hard_min_dt(),
                        )
                        .max(timestep.hard_min_dt())
                        .min(timestep.max_dt())
                    })
                    .min(max_step);
                let fitted = breakpoints::fit_model_interval(
                    t,
                    target,
                    dt,
                    timestep.hard_min_dt(),
                    max_step,
                    candidate_maximum,
                    target == tstop && pending_exact_event_time != Some(target),
                )?;
                if fitted != dt {
                    dt = fitted;
                    exact_device_event_time = pending_exact_event_time
                        .filter(|event| *event == target && dt >= target - t);
                    candidate_step_time = canonical_transient_step_time_with_device_event(
                        t,
                        dt,
                        tstop,
                        exact_device_event_time.or(exact_grid_time),
                    );
                    at_breakpoint = exact_device_event_time.is_some()
                        || breakpoints.at_breakpoint(candidate_step_time);
                }
            }
            if locked_grid.is_none()
                && pending_exact_event_time == physical_event_time
                && let Some(fitted) = fit_physical_event_approach(
                    PhysicalStepWindow {
                        accepted_time: t,
                        stop_time: tstop,
                        hard_min_dt: timestep.hard_min_dt(),
                        persistent_maximum: max_step,
                        controller_maximum: timestep.max_dt(),
                    },
                    StepProposal {
                        dt,
                        time: candidate_step_time,
                        exact_event_time: exact_device_event_time,
                    },
                    physical_event_time,
                    numerical.timestep,
                )?
            {
                dt = fitted.dt;
                exact_device_event_time = fitted.exact_event_time;
                candidate_step_time = fitted.time;
                at_breakpoint = exact_device_event_time.is_some()
                    || breakpoints.at_breakpoint(candidate_step_time);
            }
            // Exact histories cannot be snapped to the horizon after solving.
            // Xyce's policy never balances the steps before a breakpoint, so
            // repeated additions of one step can stop a few ulps short of the
            // horizon, a remainder Xyce never solves: its run is finished once
            // the clock is that close (`XYCE_FINISH_TOLERANCE`). Avoid a
            // separate near-zero solve for accumulated clock roundoff. A retry
            // after a rejected step is never stretched back onto the stop:
            // Xyce accepts the shortened step, and a clock inside that window
            // has finished the run.
            let xyce_finish_tolerance =
                if numerical.timestep == TimestepPolicy::Xyce && retry_count == 0 {
                    XYCE_FINISH_TOLERANCE * tstop.abs()
                } else {
                    0.0
                };
            if (has_exact_transient_history || xyce_finish_tolerance > 0.0)
                && locked_grid.is_none()
                && let Some(fitted) = fit_roundoff_stop_approach(
                    PhysicalStepWindow {
                        accepted_time: t,
                        stop_time: tstop,
                        hard_min_dt: timestep.hard_min_dt(),
                        persistent_maximum: max_step,
                        // Preserve source-activity and model bounds already applied.
                        controller_maximum: timestep.max_dt().min(dt),
                    },
                    StepProposal {
                        dt,
                        time: candidate_step_time,
                        exact_event_time: exact_device_event_time,
                    },
                    xyce_finish_tolerance,
                )
            {
                dt = fitted.dt;
                candidate_step_time = fitted.time;
                at_breakpoint = breakpoints.at_breakpoint(candidate_step_time);
            }
            // Where the sources stand at the end of this step, for the
            // recovery paths that ask how far they move over it.
            let mut source_activity_end = candidate_step_time;
            // Reapply after replay, source bias and interval fitting. Even an
            // addition rounded onto the deadline must use its original clock.
            if let Some(deadline) = physical_event_time
                && candidate_step_time >= deadline
            {
                // The landing is at least one floor away, or a point of the
                // floor grid, whose spacing rounds to either side of it.
                dt = dt.min((deadline - t).max(timestep.hard_min_dt()));
                exact_device_event_time = Some(deadline);
                at_breakpoint = true;
                locked_step_lands_on_grid = locked_grid
                    .as_ref()
                    .and_then(|grid| grid.get(locked_cursor))
                    .is_some_and(|target| *target == deadline);
                source_activity_end = deadline;
            }
            // A step raised to the floor can pass a breakpoint closer than the
            // floor, and acceptance would then snap the clock back onto it: the
            // point is labelled with the breakpoint's time but integrated over
            // the whole step. Three activations of a module 1 fs apart under a
            // 10 fs floor advanced the clock 1, 1 and 10 fs over 30 fs of
            // integration, and the response led its labels by 19 fs. The step
            // is cut to the breakpoint instead, so the interval integrated is
            // the clock's advance. A gap within rounding of the accepted time,
            // or below the generated `ddt` floor, is not an interval: that step
            // keeps the floor and is snapped as before.
            if locked_grid.is_none()
                && exact_device_event_time.is_none()
                && !has_exact_transient_history
            {
                let candidate = canonical_transient_step_time(t, dt, tstop);
                let clock = breakpoints.snap_to_breakpoint(candidate);
                let roundoff = 64.0 * Value::EPSILON * candidate.abs().max(clock.abs());
                if clock < candidate - roundoff
                    && clock - t > roundoff.max(model_min_dt)
                    && clock < tstop
                {
                    dt = clock - t;
                    at_breakpoint = true;
                    source_activity_end = clock;
                }
            }
            if fixed_method.is_none() {
                trapgear.set_at_breakpoint(at_breakpoint);
            } else if let Some(method) = fixed_method {
                trapgear.force_method(method);
            }
            // Native source rules solve a step that lands on a breakpoint with
            // every independent source at its left limit, the value it held up
            // to the breakpoint. Whatever a source does at the breakpoint — a
            // vertical PWL knot, a TRRANDOM sample, a delayed PWL's first
            // value — then happens in the step that leaves it, which restarts
            // at order one, and the landing interval is smooth
            // (`BreakpointLanding::Smooth`). ngspice evaluates a PWL knot the
            // same way; both reference dialects keep their published values.
            //
            // `t + (breakpoint - t)` can round an ulp past the breakpoint,
            // where every side of a source is its right limit, so a landing
            // that rounding alone moved off its breakpoint is solved at the
            // breakpoint's own clock. A wider merge window is not closed: an
            // activation inside it would be stepped over.
            let left_limit_landing = incoming_source_limits
                && at_breakpoint
                && (locked_grid.is_none() || segment_from_image)
                && !has_exact_transient_history;
            let breakpoint_clock = (left_limit_landing && exact_device_event_time.is_none())
                .then(|| {
                    let candidate = canonical_transient_step_time(t, dt, tstop);
                    let clock = breakpoints.snap_to_breakpoint(candidate);
                    let roundoff = 64.0 * Value::EPSILON * candidate.abs().max(clock.abs());
                    ((clock - candidate).abs() <= roundoff).then_some(clock)
                })
                .flatten()
                .filter(|time| *time > t && *time <= tstop);
            let step_time = canonical_transient_step_time_with_device_event(
                t,
                dt,
                tstop,
                exact_device_event_time
                    .or(exact_grid_time)
                    .or(breakpoint_clock),
            );
            // A synthetic breakpoint at an already accepted time would
            // equalize earlier intervals, round dt by subtraction and
            // restart the controller at one tenth of its proposal. Only
            // impose a stop if this trial would actually pass it.
            let overrun = checkpoint_stop.filter(|&stop| step_time > stop);
            if let Some(stop) = overrun
                && (!probe_checkpoint_truncation || at_breakpoint || analysis_first_step_pending)
            {
                checkpoint_stop::insert_stop(&mut breakpoints, stop, step_time)?;
                continue;
            }
            // A coupled code-model event is landed exactly, but one whose
            // readers drive no analog output is a landing only, as the
            // uncoupled queue's is (`BreakpointManager::replace_landings`):
            // nothing analog steps there, so the step is cut to it like any
            // breakpoint's and the step after it is the controller's.
            let landing_only = exact_device_event_time.is_some_and(|time| {
                Some(time) == pending_veriloga_event_time
                    && pending_landing_serves_activation
                    && pending_analog_model_event.is_none()
                    && breakpoints.lands_without_restart(time)
            });
            let landed_device_event = exact_device_event_time.is_some() && !landing_only;
            let breakpoint_landing = if at_breakpoint {
                Self::classify_breakpoint_landing(
                    &circuit,
                    &breakpoints,
                    LandingClock {
                        step_time,
                        stop_time: tstop,
                        model_event: exact_device_event_time
                            .filter(|time| Some(*time) == pending_veriloga_event_time)
                            .and(pending_analog_model_event),
                    },
                )
            } else {
                BreakpointLanding::Smooth
            };
            let physical_event = physical_event_time == Some(step_time);
            let trial_phase_context = bjt::BjtPhaseContext {
                incoming_from: physical_landing
                    .filter(|_| physical_event)
                    .map(|landing| landing.from),
                input_left_limits: None,
            };
            let trial_source_side = if physical_event || left_limit_landing {
                crate::circuit::SourceTimeSide::LeftLimit
            } else if has_exact_transient_history {
                crate::circuit::SourceTimeSide::RightLimit
            } else {
                crate::circuit::SourceTimeSide::Published
            };
            circuit.prepare_prescribed_capacitor_voltages(step_time, trial_source_side);
            // Where the clock stood before this attempt. The accepted time is
            // not necessarily `t + dt`: exact clocks survive arithmetic
            // roundoff, and ordinary non-phase paths may snap breakpoints.
            // The realized advance determines whether the run progresses.
            let step_started_at = t;
            if landed_device_event {
                // Landing on an event is the other way this step gets cut, and
                // a run of landings hands the restart the width of the last
                // one exactly as a refinement chase does. A Verilog-A event
                // below the hard minimum lands one hard minimum away, so
                // without this the restart after it is a tenth of the floor —
                // clamped back up to the floor, and doubled out of it one
                // accepted point at a time. `get_or_insert` keeps the first
                // proposal of a run of landings, which is the one an event
                // actually interrupted.
                veriloga_refinement_approach_step.get_or_insert(proposal_before_event_cut);
            }
            let analysis_initial_step = false;
            let analysis_final_step =
                transient_horizon_reached(numerical.timestep, step_time, tstop);
            let legacy_bjt_retry_floor_dt = has_bjts
                .then(|| {
                    let source_activity_delta = Self::startup_source_activity_delta_for_retry_floor(
                        &circuit,
                        t,
                        dt,
                        tstop,
                        initial_step,
                        timestep.preferred_min_dt(),
                    );
                    Self::legacy_bjt_startup_retry_floor(
                        has_bjts,
                        step_time,
                        hinted_max_step,
                        source_activity_delta,
                        initial_step,
                        timestep.preferred_min_dt(),
                    )
                })
                .flatten();
            let newton_step_delta_limit = Self::startup_step_delta_limit(
                initial_solution_mode,
                step_time,
                hinted_max_step,
                if legacy_ngspice_bjt_only_nonlinearity {
                    LEGACY_NGSPICE_BJT_NEWTON_ITER_DELTA_V
                } else {
                    MAX_NEWTON_ITER_DELTA_V
                },
            );
            let force_accept_delta_limit = Self::startup_force_accept_delta_limit(
                initial_solution_mode,
                step_time,
                hinted_max_step,
                MAX_FORCE_ACCEPT_DELTA_V,
            );
            let run_method = current_integration_method(&trapgear);
            let locked_edge_order_reset = locked_edge_order
                && breakpoints.at_breakpoint(t)
                && !breakpoints.lands_without_restart(t);
            // Only a locked grid and Xyce's OneStep ask what the topology keeps.
            let xyce_one_step_stateful_topology = (locked_grid.is_some()
                || numerical.timestep == TimestepPolicy::Xyce)
                && (Self::xyce_one_step_requires_order_one_for_ic_branch(&circuit)
                    || Self::xyce_one_step_requires_order_one_for_stateful_topology(&circuit)
                    || !circuit.tlines.is_empty()
                    || !circuit.coupled_tlines.is_empty());
            let locked_reference_order_restart = !xyce_one_step_stateful_topology
                && locked_grid.as_ref().is_some_and(|grid| {
                    Self::requires_locked_grid_order_restart(
                        numerical.timestep,
                        grid,
                        locked_cursor,
                        breakpoints.at_breakpoint(step_time),
                    )
                });
            // A locked oracle grid contains accepted points only.  Its interval
            // ratios therefore cannot identify the rejected candidates that
            // changed Xyce's OneStep order; the replay path above preserves
            // those candidates and the estimator's accepted-state history.
            // Resume is a breakpoint-style integration restart. The checkpoint
            // supplies the accepted solution but deliberately omits nonlinear
            // charge histories and their timestep provenance, so the first real
            // post-resume interval must be order one. Rejected attempts do not
            // append a result point and therefore remain order one; after any
            // accepted path commits the interval, native fixed Gear2 naturally
            // returns to its preserved order-two `trap_order` on the next step.
            // Xyce clips an already-proposed interval to a breakpoint without
            // changing that interval's order. Its integration reinitialize
            // happens only after the landing point is accepted, so the first
            // interval *leaving* the breakpoint is the order-one step.
            let is_first_resumed_interval = resume_is_restart_normalized && rows.points() == 1;
            let landing_forces_order_one = (at_breakpoint
                && Self::breakpoint_landing_forces_order_one(
                    numerical.timestep,
                    breakpoint_landing,
                ))
                || locked_edge_order_reset
                || locked_reference_order_restart;
            let step_trap_order = if physical_sources.is_some()
                && native_predictor_local
                && run_method == IntegrationMethod::Gear2
                && bjt_history.accepted_dt_prev_prev == 0.0
            {
                // The outgoing epoch has no older charge/flux state. Use one
                // BE interval, including all of its rejected retries, before
                // Gear2 can use two outgoing accepted states again.
                1
            } else if is_first_resumed_interval {
                order_after_restart
            } else {
                Self::step_trapezoidal_order(run_method, trap_order, landing_forces_order_one)
            };
            let trapezoid_step =
                if run_method == IntegrationMethod::Trapezoidal && step_trap_order == 2 {
                    next_trapezoid_step
                } else {
                    TrapezoidStep::Plain
                };
            // The mean of the two rules is controlled as Gear's is: it reads
            // two accepted states, and its error is at most Gear's.
            let current_method = if trapezoid_step == TrapezoidStep::Plain {
                run_method
            } else {
                IntegrationMethod::Gear2
            };
            let step_restarts = if current_method == IntegrationMethod::BackwardEuler {
                is_first_resumed_interval || restart_pending || landing_forces_order_one
            } else {
                step_trap_order <= 1
            };
            let xyce_one_step = numerical.timestep == TimestepPolicy::Xyce
                && !xyce_one_step_stateful_topology
                && matches!(
                    current_method,
                    IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
                )
                && (circuit.couplings.is_empty() || circuit.has_only_xyce_core_inductors());
            let xyce_one_step_order2 = xyce_one_step
                && step_trap_order == 2
                && matches!(
                    current_method,
                    IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
                );
            if xyce_lte_restart_first_step {
                lte_estimator.seed_restart_timestep(dt);
            }
            let effective_companion_method =
                Self::effective_companion_method(current_method, step_trap_order);
            let coeff = if let Some(coeff) =
                trapezoid_step.coefficients(dt, bjt_history.accepted_dt_prev)
            {
                coeff
            } else if effective_companion_method == IntegrationMethod::Trapezoidal {
                modified_trapezoidal_coefficients
            } else {
                CompanionCoefficients::for_method_with_previous_step(
                    effective_companion_method,
                    dt,
                    bjt_history.accepted_dt_prev,
                )
            };
            #[cfg(feature = "veriloga")]
            carried_errors.install_rule(
                &mut circuit,
                (run_method == IntegrationMethod::Trapezoidal && step_trap_order == 2).then(|| {
                    CompanionCoefficients::gear2_variable_step(dt, bjt_history.accepted_dt_prev)
                }),
                dt,
            )?;
            let truncation_step = TruncationStep {
                method: current_method,
                trap_order: step_trap_order,
                dt,
                coeff,
            };
            // The native BSIM4 transient-NQS state was validated and released
            // with fixed BDF2 coefficients. Keep that compact-model contract
            // isolated from variable-step Gear12; applying the latter to the
            // charge-deficit state produces a large ngspice-46 mismatch after
            // sharp source edges. QS BSIM4 and every other device family keep
            // the requested nonuniform coefficients, and so does a step that
            // the trapezoidal method takes by another rule.
            let bsim4_trnqs_coeff = if native_predictor_local
                && effective_companion_method == IntegrationMethod::Gear2
                && trapezoid_step == TrapezoidStep::Plain
            {
                CompanionCoefficients::gear2()
            } else {
                coeff
            };
            let suppress_gate_charge = false;
            if let Some(load) = network_load.as_mut() {
                load.begin_attempt(&circuit, step_time, dt, &coeff, trial_source_side);
            }
            if let Some(load) = bsim4_load.as_mut() {
                load.begin_attempt(
                    &circuit,
                    step_time,
                    dt,
                    &coeff,
                    &bsim4_trnqs_coeff,
                    trial_source_side,
                );
            }
            let mut rejected_attempt_nonlinear_state = if circuit.has_nonlinear_devices() {
                if let Some(mut snapshot) = rejected_attempt_nonlinear_state_scratch.take() {
                    circuit.share_transient_trial_state_snapshot(
                        &mut snapshot,
                        matrix.team(),
                        network_load.as_ref().and_then(NetworkLoad::team),
                    );
                    Some(snapshot)
                } else {
                    Some(circuit.transient_trial_state_snapshot())
                }
            } else {
                None
            };
            if let Err(error) = circuit.prepare_xyce_team_resistance_noise_trial(step_time) {
                if let Some(snapshot) = rejected_attempt_nonlinear_state.take() {
                    circuit.restore_nonlinear_state(snapshot);
                }
                return Err(SimulationError::Circuit(error));
            }
            macro_rules! restore_rejected_transient_nonlinear_state {
                () => {{
                    // Xyce OneStep/Gear12 intentionally does not call
                    // restoreHistory for ERROPTION=1 rejection. Its psi
                    // coefficient history advances with the failed attempt;
                    // only ERROPTION=0 performs the one-sided rollback.
                    lte_estimator.reject_xyce_attempt(!xyce_iteration_error_control);
                    if let Some(snapshot) = rejected_attempt_nonlinear_state.as_ref().cloned() {
                        if circuit.has_xyce_core_inductors() {
                            circuit.restore_nonlinear_state_preserving_xyce_core_level2_carry(
                                snapshot,
                            );
                        } else {
                            circuit.restore_nonlinear_state(snapshot);
                        }
                    }
                }};
            }
            let mut candidate_model_finish = None;
            // What this attempt's last residual proof read off its settled
            // mixed trial, for the inspection of the same candidate.
            let mut residual_mixed_inspection = None;
            // Where the solver stands before a landing that keeps order two
            // and may turn out to hold its event's change. The solve at order
            // one then starts from there, as it does where the change was
            // foreseen.
            let landing_solver = if landed_device_event
                && size > 0
                && breakpoint_landing == BreakpointLanding::Smooth
                && pending_analog_model_event == Some(AnalogEventLanding::LeftLimit)
                && Self::step_trapezoidal_order(
                    run_method,
                    trap_order,
                    Self::breakpoint_landing_forces_order_one(
                        numerical.timestep,
                        BreakpointLanding::AnalogModelEvent,
                    ),
                ) < step_trap_order
                && circuit.veriloga_equations_step_in_place()
            {
                matrix.close_newton_solve();
                Some((matrix.solver_mark(), matrix.capture_solver_checkpoint()?))
            } else {
                None
            };
            macro_rules! reject_for_veriloga_event_refinement {
                ($candidate_solution:expr, $candidate_time:expr, $phase_start:expr) => {{
                    let mut discontinuity = false;
                    let code_model_event = circuit.xspice_candidate_event_time(t, $candidate_time);
                    // A junction that stopped conducting inside the step, or a
                    // switch that changed there (`conduction_change`).
                    let conduction_change = match conduction_changes.as_mut().and_then(|search| {
                        search.cut(
                            &circuit,
                            (t, &solution),
                            ($candidate_time, $candidate_solution),
                            step_trap_order,
                            timestep.hard_min_dt(),
                            transient_lte_reltol,
                            transient_lte_reltol * hinted_max_step,
                        )
                    }) {
                        Some(conduction_change::ConductionCut::Land(time)) => Some(time),
                        Some(conduction_change::ConductionCut::OrderOne) => {
                            self.record_convergence(|quality| quality.record_timestep_reduction());
                            trap_order = 1;
                            restart_pending = true;
                            timestep.force_step(dt);
                            restore_rejected_transient_nonlinear_state!();
                            total_middle_nanos += $phase_start.elapsed().as_nanos();
                            continue;
                        }
                        None => None,
                    };
                    let inspects_models =
                        circuit.has_any_veriloga_devices() || code_model_event.is_some();
                    // A circuit with a junction or switch to watch inspects
                    // every candidate, so a landing that cuts nothing ends the
                    // run of refinements as any model's does.
                    if inspects_models || conduction_changes.is_some() {
                        let mut model_candidate = if inspects_models {
                            Self::evaluate_analog_candidate(&mut circuit, &mut matrix, $candidate_solution)?;
                            Self::inspect_transient_model_candidate(
                                abort,
                                &mut circuit, $candidate_time, dt, $candidate_solution,
                                XspiceCompanionPolicy { coefficients: &coeff, xyce_one_step_order2 },
                                timestep.hard_min_dt(), analysis_initial_step, analysis_final_step,
                                residual_mixed_inspection.take(),
                            )?
                        } else {
                            super::analog_tasks::TransientModelCandidate {
                                finish: None,
                                refinement_time: None,
                                analog_event_root: None,
                                discontinuity: false,
                            }
                        };
                        // A code model's own event this candidate stepped
                        // past, or a change of conduction, is landed on as a
                        // mixed module's A/D crossing is, whichever comes
                        // first.
                        let model_root = model_candidate.refinement_time;
                        for event in [code_model_event, conduction_change].into_iter().flatten() {
                            if model_candidate.refinement_time.is_none_or(|root| event < root) {
                                model_candidate.refinement_time = Some(event);
                                model_candidate.analog_event_root = None;
                            }
                        }
                        // A root the solver cannot separate from the accepted
                        // point is landed on the earliest interior time it can
                        // reach; one whose landing is not interior at all is
                        // resolved by accepting the candidate endpoint, which
                        // is the nearest analog time to it. Both are the
                        // contract `landed_veriloga_event_time` documents, and
                        // both replace a refusal over analog resolution alone.
                        let mut refinement = model_candidate.refinement_time;
                        if let Some(target) = refinement
                            && target.is_finite()
                            && target > t
                            && target < $candidate_time
                            && target - t < timestep.hard_min_dt()
                        {
                            let landed = landed_veriloga_event_time(
                                &mut veriloga_floor_grid,
                                target,
                                t,
                                timestep.hard_min_dt(),
                            tstop,
                            )?;
                            refinement = (landed < $candidate_time).then_some(landed);
                        }
                        if let Some(target) = refinement {
                            let accepted_time = t;
                            let candidate_time = $candidate_time;
                            let refinement_dt = target - accepted_time;
                            if !target.is_finite()
                                || target <= accepted_time
                                || target >= candidate_time
                                || !refinement_dt.is_finite()
                            {
                                restore_rejected_transient_nonlinear_state!();
                                return Err(SimulationError::Circuit(format!(
                                    "Verilog-A event refinement target {target} is not strictly inside transient interval ({accepted_time}, {candidate_time})"
                                )));
                            }
                            // The root lies before this candidate's end: the
                            // bracket the step after an unresolved landing
                            // resumes in.
                            if model_candidate.analog_event_root.is_some() {
                                veriloga_chase_root_bound = Some(match veriloga_chase_root_bound {
                                    Some(bound) if bound > accepted_time => {
                                        bound.min(candidate_time)
                                    }
                                    _ => candidate_time,
                                });
                            }
                            // A chase that has already landed (its approach
                            // step is recorded) and whose next chord root keeps
                            // falling back onto the point it landed on is regula
                            // falsi stagnating on a curved crossing: each
                            // landing reads the old side by roundoff, the
                            // interrupted proposal restores the same far
                            // endpoint, and the chord moves by a sliver -- C4's
                            // comparator settling through vcc/2 advanced 0.4 fs
                            // per landed point. Once that has repeated, halve
                            // the bracket instead of landing; an ordinary
                            // shorter attempt either holds the root, whose chord
                            // is then taken over the shorter interval, or
                            // advances half the interval. A single close root
                            // after a landing -- the next edge of a fast
                            // digital pattern -- is landed as before.
                            let interval = candidate_time - accepted_time;
                            let half = 0.5 * interval;
                            let stagnating = veriloga_refinement_approach_step.is_some()
                                && refinement_dt <= interval * VERILOGA_ROOT_STAGNATION_FRACTION;
                            stagnant_root_landings = if stagnating {
                                stagnant_root_landings.saturating_add(1)
                            } else {
                                0
                            };
                            if stagnant_root_landings > VERILOGA_ROOT_STAGNATION_LANDINGS
                                && half > timestep.hard_min_dt()
                            {
                                self.record_convergence(|quality| {
                                    quality.record_timestep_reduction()
                                });
                                trap_order = Self::trapezoidal_order_after_timestep_control_reject(
                                    step_trap_order,
                                );
                                timestep.force_step(half);
                                restore_rejected_transient_nonlinear_state!();
                                total_middle_nanos += $phase_start.elapsed().as_nanos();
                                continue;
                            }
                            // A model's root that every shorter candidate from
                            // one accepted point still finds inside itself, at
                            // much the same share of its length, is not one the
                            // chords converge on: the solution steps at the
                            // accepted point by more than a chord resolves, as a
                            // comparator settling onto its converter's threshold
                            // does by a few hundred nanovolts, and the chase
                            // cut ever shorter candidates until its refinements
                            // ran out. After `VERILOGA_ROOT_CHORD_CUTS` cuts
                            // that close on the root no faster than halving
                            // would, the next such candidate ends one solver
                            // floor past the accepted point, the question a
                            // drive's step there is asked
                            // (`first_landing_after`): a crossing the solution
                            // stepped through at the accepted point is that
                            // candidate's own and is accepted there, and a
                            // later root is chased on from it. A chord that
                            // converges is left to land on its root.
                            let model_cut =
                                (model_root == Some(target)).then_some(candidate_time - target);
                            let slow_cut = model_cut
                                .zip(model_root_last_cut)
                                .is_some_and(|(cut, last)| cut >= 0.5 * last);
                            let (target, refinement_dt) = if slow_cut
                                && model_root_slow_cuts >= VERILOGA_ROOT_CHORD_CUTS
                                && refinement_dt > timestep.hard_min_dt()
                                && model_root_probe_landing != Some(accepted_time)
                            {
                                let landed = landed_veriloga_event_time(
                                    &mut veriloga_floor_grid,
                                    accepted_time,
                                    accepted_time,
                                    timestep.hard_min_dt(),
                                    tstop,
                                )?;
                                if landed < target {
                                    model_root_probe_landing = Some(landed);
                                    (landed, landed - accepted_time)
                                } else {
                                    (target, refinement_dt)
                                }
                            } else {
                                (target, refinement_dt)
                            };
                            if model_root == Some(target) {
                                model_root_slow_cuts = if slow_cut {
                                    model_root_slow_cuts.saturating_add(1)
                                } else {
                                    0
                                };
                                model_root_last_cut = model_cut;
                            }
                            veriloga_event_refinement_count =
                                veriloga_event_refinement_count.saturating_add(1);
                            if veriloga_event_refinement_count > MAX_VERILOGA_EVENT_REFINEMENTS {
                                restore_rejected_transient_nonlinear_state!();
                                return Err(SimulationError::Circuit(format!(
                                    "Verilog-A event root failed to satisfy its time and expression tolerances after {MAX_VERILOGA_EVENT_REFINEMENTS} refinements at t={accepted_time:.16e}s"
                                )));
                            }
                            pending_veriloga_event_time = Some(target);
                            pending_analog_model_event = model_candidate.analog_event_root;
                            pending_landing_serves_activation = false;
                            // Recorded before the chase's first cut, so the
                            // step this root interrupted survives it.
                            veriloga_refinement_approach_step
                                .get_or_insert_with(|| timestep.dt().max(dt));
                            retry_count = retry_count.saturating_add(1);
                            event_refinement_retries = event_refinement_retries.saturating_add(1);
                            self.record_convergence(|quality| quality.record_timestep_reduction());
                            trap_order = Self::trapezoidal_order_after_timestep_control_reject(
                                step_trap_order,
                            );
                            timestep.force_step(refinement_dt);
                            restore_rejected_transient_nonlinear_state!();
                            total_middle_nanos += $phase_start.elapsed().as_nanos();
                            continue;
                        }
                        // A crossing whose root is an event landing itself is
                        // found by the landing's own solve, not before it.
                        // Where its module turned with it, the landing holds
                        // the change after all, and the same step is solved
                        // again at the order such a landing takes.
                        if let Some((mark, pivots)) = &landing_solver
                            && circuit.veriloga_candidate_holds_event_change()
                        {
                            pending_analog_model_event = Some(AnalogEventLanding::MayHoldChange);
                            matrix.close_newton_solve();
                            if matrix.solver_mark() != *mark {
                                matrix.return_solver_to(*mark, pivots)?;
                            }
                            timestep.force_step(dt);
                            restore_rejected_transient_nonlinear_state!();
                            total_middle_nanos += $phase_start.elapsed().as_nanos();
                            continue;
                        }
                        // Any accepted point changes the interpolation lower
                        // endpoint. The acceptance path below replaces an old
                        // secant target with the next accepted timer target (or
                        // `None`) after it commits the Verilog-A state.
                        veriloga_event_refinement_count = 0;
                        model_root_slow_cuts = 0;
                        model_root_last_cut = None;
                        candidate_model_finish = model_candidate.finish;
                        discontinuity = model_candidate.discontinuity;
                    }
                    discontinuity
                }};
            }
            macro_rules! finalize_model_finish_candidate {
                () => {{
                    if !analysis_final_step && let Some(finish) = candidate_model_finish.take() {
                        // Repeat the accepted numerical candidate with
                        // final_step before publishing its equations or state.
                        tstop = step_time;
                        pending_model_finish = Some(finish);
                        lte_estimator.reject_xyce_attempt(true);
                        if let Some(snapshot) = rejected_attempt_nonlinear_state.take() {
                            circuit.restore_nonlinear_state(snapshot);
                        }
                        timestep.force_step(dt);
                        continue;
                    }
                }};
            }
            for dev in &circuit.b3soi.devices {
                dev.begin_transient_timestep_iteration(dt, b3soi_history.accepted_dt_prev);
            }
            for dev in &circuit.b3soi_fd.devices {
                dev.begin_timestep_iteration();
            }
            for dev in &circuit.b3soi_pd.devices {
                dev.begin_timestep_iteration();
            }

            // A provisional seed needs bounded Newton recovery, not a window
            // without integration accuracy checks. Charge/LTE estimators and
            // order promotion use their own accepted-history readiness below.
            let linearized_startup_recovery_points = matches!(
                initial_solution_mode,
                startup::InitialSolutionMode::LinearizedSeed
            ) && accepted_interval_count.saturating_add(1)
                <= LINEARIZED_STARTUP_RECOVERY_POINTS;
            let startup_recovery = linearized_startup_recovery_points
                || Self::in_startup_recovery_window(
                    initial_solution_mode,
                    step_time,
                    hinted_max_step,
                );
            // ngspice's transient Newton never clamps node updates globally;
            // per-junction limiting inside the device models is what tames the
            // exponential nonlinearities, and large-signal switching steps are
            // expected to converge in a handful of full Newton corrections.
            // Keep RSpice's global trust region only for startup recovery
            // (where the linearized seed is too far from a physical state for
            // raw Newton) and as a rescue once a timepoint has already burned
            // retries; otherwise it throttles legitimate switching edges into
            // timestep cuts that ngspice does not perform, skewing waveform
            // parity at every fast edge.
            let conservative_limiting_active = requires_conservative_nonlinear_limiting
                && (startup_recovery
                    || newton_recovery_retries(retry_count, event_refinement_retries)
                        >= CONSERVATIVE_LIMITING_RETRY_THRESHOLD);

            total_top_nanos += attempt_top_start.elapsed().as_nanos();
            let setup_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            lte_estimator.begin_xyce_attempt(dt, step_trap_order);
            // Prepare for Newton iteration at this timestep by seeding the full
            // algebraic solution vector from accepted history when a predictor
            // state is available. ngspice's `NIpred()` predicts every solver
            // unknown, including branch-current equations, not just node
            // voltages. Matching that behavior materially improves the initial
            // Newton guess for source-heavy compact-model decks.
            let predicted = lte_estimator.predict_solution_into(
                dt,
                current_method,
                step_trap_order,
                &mut predicted_solution,
            );
            if predicted {
                new_solution.clone_from(&predicted_solution);
            } else {
                new_solution.clone_from(&solution);
            }
            if let Some(load) = network_load.as_ref() {
                circuit.enforce_ideal_voltage_constraint_values(
                    &mut new_solution,
                    load.source_voltages(),
                    step_time,
                )?;
            } else {
                circuit.enforce_ideal_voltage_constraints_on_side(
                    &mut new_solution,
                    step_time,
                    trial_source_side,
                )?;
            }
            for (i, value) in new_solution.iter_mut().enumerate() {
                if !value.is_finite() {
                    *value = solution[i];
                }
            }
            if conservative_limiting_active {
                let damped = Self::limit_transient_node_voltage_updates(
                    &mut new_solution,
                    &solution,
                    num_nodes,
                    newton_step_delta_limit,
                    &force_accept_protected_nodes,
                );
                if damped {
                    circuit.enforce_ideal_voltage_constraints_on_side(
                        &mut new_solution,
                        step_time,
                        trial_source_side,
                    )?;
                }
                Self::clip_ideal_output_common_modes(
                    &solution,
                    &mut new_solution,
                    newton_step_delta_limit,
                    &ideal_output_pairs,
                );
            }
            // Xyce's transient NOX solver freezes one weight per MNA unknown
            // from the initial timepoint iterate and the previously accepted
            // solution.  Keep those weights immutable across every Newton
            // correction and globalization trial for this attempted step.
            let damped_first_solver_call = xyce_damped_first_solver_call;
            if uses_xyce_damped_solver {
                // Xyce increments iNumCalls_ after every nonlinear solve,
                // including a failed/rejected attempt.  Consume the first-call
                // special case exactly once over the whole transient run.
                xyce_damped_first_solver_call = false;
            }
            let transient_newton_update_weights = if uses_xyce_damped_solver {
                damped_status::xyce_damped_transient_weights(
                    &new_solution,
                    &solution,
                    self.transient_nonlinear_reltol(),
                    self.transient_nonlinear_abstol(),
                    damped_first_solver_call,
                )
            } else {
                self.transient_newton_update_weights(&new_solution, &solution)
            };
            if b3soi_first_transient_handoff && accepted_interval_count == 0 {
                Self::reseed_b3soi_first_transient_history(
                    &circuit,
                    &new_solution,
                    &mut b3soi_history,
                );
            }
            let mut nonlinear_state_matches_new_solution = false;
            let mut system_matches_new_solution = false;
            let mut had_solver_candidate = false;
            // Whether THIS attempt is the one that refused a trial, as opposed
            // to an earlier attempt at the same timepoint whose diagnostic the
            // step is still carrying. It decides which of the two the
            // exhausted step reports as its headline.
            let mut attempt_rejected_nonfinite_trial = false;
            // A device that cannot evaluate finitely at a Newton TRIAL point,
            // or an assembled system that overflows there, has rejected that
            // iterate, not the run: Spectre and ngspice cut dt and try again,
            // exactly as they do for a failed linear solve (the `Err(e)` arm
            // at the bottom of the Newton loop). Expanding at a trial stamp
            // leaves `converged` false, so the shared recovery path below
            // shrinks the step, rolls the device state back, and retries.
            // Every other stamping failure is structural and still ends the
            // run where it happens (see `rejectable_trial_detail`).
            macro_rules! stamp_trial_or_reject {
                ($stamp:expr) => {
                    match $stamp {
                        Ok(value) => value,
                        Err(error) => {
                            let Some(detail) = rejectable_trial_detail(&error) else {
                                return Err(error);
                            };
                            log::debug!(
                                "Rejecting a non-finite trial iterate at t={:.6e}, dt={:.3e}: {}",
                                step_time,
                                dt,
                                detail
                            );
                            nonfinite_trial_failure = Some((detail, step_time, dt));
                            attempt_rejected_nonfinite_trial = true;
                            had_solver_candidate = false;
                            break;
                        }
                    }
                };
            }
            // Merit-gated Newton globalization state: the true nonlinear
            // residual norm of the previously stamped iterate, the iterate
            // itself, and any backtracking search currently walking a
            // rejected step (see transient/globalization.rs).
            let mut merit_backtrack: Option<(
                globalization::NewtonMeritBacktrack,
                TransientMeritRollback,
            )> = None;
            let mut last_stamped_iterate: Vec<Value> = Vec::new();
            let mut penultimate_stamped_iterate: Vec<Value> = Vec::new();
            let mut merit_cycle_detected = false;
            let mut last_stamped_merit = Value::INFINITY;
            let merit_globalization_retry = std::mem::take(&mut merit_retry_pending);
            // A globalized retry judges its steps by the assembled system.
            let loads_bsim4 = bsim4_load.is_some() && !merit_globalization_retry;
            let loads_network = network_load.is_some() && !merit_globalization_retry;

            // Newton-Raphson iteration for this timestep.
            // Classic SPICE transient analysis uses the transient-specific ITL4
            // budget, not the DC operating-point iteration limit.
            let tran_max_iterations = self.transient_newton_iteration_budget(startup_recovery);
            let uses_xyce_nox_status = numerical.nonlinear == NonlinearPolicy::Xyce
                && self.config.transient_nonlinear_nox.unwrap_or(false);
            let mut xyce_nox_status = uses_xyce_nox_status.then(|| {
                nox_status::XyceTransientNoxStatus::with_return_codes(
                    tran_max_iterations,
                    xyce_return_codes,
                )
            });
            let mut xyce_weighted_update_norm = None;
            // Portless models still execute the candidate/acceptance lifecycle
            // below, but there are no circuit equations to solve.
            if size == 0 {
                #[cfg(feature = "veriloga")]
                circuit
                    .prepare_veriloga_timepoint_with_policy(
                        step_time,
                        dt,
                        XspiceCompanionPolicy {
                            coefficients: &coeff,
                            xyce_one_step_order2,
                        },
                        analysis_initial_step,
                        analysis_final_step,
                    )
                    .map_err(SimulationError::Circuit)?;
                #[cfg(feature = "veriloga-builtins-base")]
                circuit
                    .prepare_generated_veriloga_timepoint(
                        step_time,
                        dt,
                        &coeff,
                        if xyce_one_step_order2 { 2.0 } else { 1.0 },
                        analysis_initial_step,
                        analysis_final_step,
                    )
                    .map_err(SimulationError::Circuit)?;
            }
            let mut converged = size == 0;
            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            circuit.forget_solved_module_charges();
            circuit.begin_newton_solve();
            // Solver-owned count for this attempted timepoint. DampedNewton's
            // `nlStep_` is one-based; NOX iteration zero is the predictor
            // before any linear solve. The outer transient attempt counter is
            // deliberately unrelated to ERROPTION step control.
            let mut nonlinear_iterations = 0_usize;
            // NOTE: an earlier fast path reused the previous accepted solution
            // without solving whenever its residual on the restamped system
            // passed the Newton tolerance (linear decks, quiet sources). That
            // check is scaled by row magnitudes dominated by the reactive
            // companion sources (r_eq*i_n ~ 2L/dt * i, g_eq*v_n ~ 2C/dt * v),
            // which dwarf the signal scale, so any exponential tail whose
            // per-step change fell below reltol * |companion source| was
            // frozen mid-decay (e.g. an RL step stopped decaying at ~reltol *
            // 2L/dt * i volts and held that value forever). Solution reuse is
            // only sound when the system is bit-identical, which dynamic
            // companion histories never are; linear decks already converge in
            // exactly one direct solve below, so the bypass bought one linear
            // solve per step at the cost of wrong waveforms. Removed.
            total_setup_nanos += setup_phase_start.elapsed().as_nanos();
            // NOX evaluates the predictor at iteration zero and the candidate
            // produced by its MAXSTEP-th solve at iteration MAXSTEP.
            let newton_status_checks = tran_max_iterations + usize::from(uses_xyce_nox_status);
            let mut refines_solve = false;
            for _iter in 0..newton_status_checks {
                if converged {
                    break;
                }
                if abort.is_aborted() {
                    log::info!(
                        "Transient simulation aborted during Newton solve at t={:.3e}s ({:.1}% complete, {} step attempts)",
                        t,
                        (t / tstop) * 100.0,
                        total_step_attempts
                    );
                    return Err(SimulationError::Aborted);
                }
                let iteration_delta_limit =
                    Self::adaptive_transient_newton_delta_limit(newton_step_delta_limit, _iter);
                let newton_stamp_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                if phase_timings.is_some() {
                    circuit.arm_device_evaluation_clock();
                }
                let transient_system_context = residual::TransientSystemContext {
                    #[cfg(feature = "veriloga")]
                    abort,
                    bjt_phase: trial_phase_context,
                    source_time_side: trial_source_side,
                    coeff: &coeff,
                    xyce_one_step,
                    xyce_one_step_order2,
                    xyce_static_history: xyce_static_history.as_deref(),
                    bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                    bjt_history: &bjt_history,
                    jfet_history: &jfet_history,
                    diode_history: &diode_history,
                    mosfet_history: &mosfet_history,
                    mosfet_companion_slots: &mosfet_companion_slots,
                    vdmos_history: &vdmos_history,
                    vdmos_companion_slots: &vdmos_companion_slots,
                    b3soi_history: &b3soi_history,
                    b3soi_zero_first_transient_charge_derivative: b3soi_first_transient_handoff
                        && accepted_interval_count == 0
                        && _iter == 0,
                    bsim3_history: &bsim3_history,
                    bsim4_history: &bsim4_history,
                    suppress_gate_charge,
                    baseline_diag_gmin: transient_baseline_diag_gmin,
                    tline_dc_refs: &tline_dc_refs,
                    coupled_tline_refs: &coupled_tline_refs,
                    analysis_initial_step,
                    analysis_final_step,
                };
                if std::mem::take(&mut system_matches_new_solution) {
                    // The status assembly or residual proof of the previous
                    // pass already holds this candidate's Jacobian and RHS.
                    #[cfg(test)]
                    residual::NEWTON_STAMPS_REUSED.with(|count| count.set(count.get() + 1));
                } else if let Some(load) = bsim4_load.as_mut().filter(|_| loads_bsim4) {
                    load.assemble(
                        &mut circuit,
                        &bsim4_history,
                        self.transient_device_convergence_criteria(),
                        &new_solution,
                        &mut matrix,
                        &mut correction_rhs,
                    );
                } else if let Some(load) = network_load.as_mut().filter(|_| loads_network) {
                    stamp_trial_or_reject!(load.assemble(
                        &mut circuit,
                        DeviceHistories {
                            bjt: &bjt_history,
                            diode: &diode_history,
                            mosfet: &mosfet_history,
                            vdmos: &vdmos_history,
                        },
                        &new_solution,
                        &mut matrix,
                        &mut correction_rhs,
                    ));
                } else {
                    stamp_trial_or_reject!(self.stamp_transient_system(
                        &mut circuit,
                        &mut matrix,
                        &mut rhs,
                        &new_solution,
                        step_time,
                        dt,
                        &transient_system_context,
                        &mut vbic_snapshot_cache,
                        !nonlinear_state_matches_new_solution,
                        if uses_xyce_damped_solver && nonlinear_state_matches_new_solution {
                            residual::CoreEvaluation::ReuseCandidate
                        } else {
                            residual::CoreEvaluation::NewCandidate
                        },
                        0.0,
                        uses_direct_device_correction.then_some(&mut correction_rhs),
                    ));
                }
                nonlinear_state_matches_new_solution = true;

                // Form the source-faithful physical residual after the
                // canonical stamp has cached the exact Core endpoint.  The
                // matrix remains the Jacobian; this RHS is the Newton
                // correction `-R` consumed by the direct path below.
                let direct_correction_rhs: Option<&[Value]> = if uses_direct_xyce_dae {
                    let vectors = xyce_direct_vectors
                        .as_mut()
                        .expect("direct Xyce DAE vectors are allocated for the gated path");
                    circuit
                        .load_direct_xyce_level2_core_dae_on_side(
                            &new_solution,
                            step_time,
                            0.0,
                            vectors,
                            transient_system_context.source_time_side,
                        )
                        .map_err(SimulationError::Circuit)?;
                    let previous_q = xyce_direct_accepted_q.as_deref().ok_or_else(|| {
                        SimulationError::Circuit("direct Xyce accepted Q history is missing".into())
                    })?;
                    let previous_static = xyce_direct_static_history.as_deref();
                    let order = if xyce_one_step_order2 {
                        XyceOneStepOrder::Second
                    } else {
                        XyceOneStepOrder::First
                    };
                    let workspace = xyce_direct_workspace
                        .as_mut()
                        .expect("direct Xyce DAE workspace is allocated for the gated path");
                    Some(stamp_trial_or_reject!(
                        workspace
                            .form_correction_rhs(vectors, previous_q, previous_static, dt, order)
                            .map_err(direct_dae_correction_error)
                    ))
                } else if uses_direct_device_correction {
                    Some(&correction_rhs)
                } else {
                    None
                };

                if uses_xyce_damped_solver && _iter == 0 {
                    let (_, predictor_residual_l2_norm) =
                        if let Some(residual) = direct_correction_rhs {
                            direct_xyce_dae_norms(residual)
                        } else {
                            stamp_trial_or_reject!(
                                matrix
                                    .raw_residual_norms(&new_solution, &rhs)
                                    .map_err(SimulationError::from)
                            )
                        };
                    if let Some(status) = xyce_damped_status.as_mut() {
                        status.begin_solve_with_initial_residual(
                            tran_max_iterations,
                            predictor_residual_l2_norm,
                        );
                    }
                }

                total_stamp_nanos += newton_stamp_start.elapsed().as_nanos();
                if phase_timings.is_some() {
                    total_device_evaluation_nanos +=
                        circuit.disarm_device_evaluation_clock().as_nanos();
                }

                // Merit-gated Newton globalization: the freshly stamped
                // system gives the true nonlinear residual at the current
                // iterate for one matrix-vector product. Judge the previous
                // Newton step with it and damp the step when it has left its
                // basin — the saturation-boundary limit cycles this breaks
                // are unreachable by timestep reduction alone (the cycle is
                // driven by the static nonlinearity, not by stiffness).
                // ngspice's NIiter has no line search, so a step's first
                // attempt runs plain Newton; only its retry after a Newton
                // failure is globalized, ahead of the timestep cut.
                let globalization_active = !is_strictly_linear_transient
                    && ((numerical.nonlinear != NonlinearPolicy::Xyce
                        && circuit.has_nonlinear_devices()
                        && merit_globalization_retry)
                        || (numerical.nonlinear == NonlinearPolicy::Xyce
                            && circuit.has_xyce_core_inductors()
                            && uses_xyce_nox_status));
                // Iteration zero has no preceding Newton step to judge. Defer
                // its merit product and rollback capture until the post-solve
                // checks prove that a second iteration is actually needed.
                // The overwhelmingly common one-solve timestep therefore
                // performs neither globalization matrix-vector product.
                if globalization_active && _iter > 0 {
                    let merit_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                    if merit_backtrack.is_none() {
                        merit_cycle_detected |=
                            globalization::NewtonMeritBacktrack::repeats_two_cycle(
                                &penultimate_stamped_iterate,
                                &last_stamped_iterate,
                                &new_solution,
                            );
                    }
                    // With a rate-limited output on its line the stamp is not
                    // the circuit's own, and its residual judges no step: a
                    // search ends at this iterate, and the next one has no
                    // merit to be compared with. An iterate that comes back
                    // even so is a cycle the line does not break, and is
                    // damped like any other.
                    let unjudged = circuit.stands_on_a_rate_limit_line() && !merit_cycle_detected;
                    if unjudged {
                        merit_backtrack = None;
                        last_stamped_merit = Value::INFINITY;
                    }
                    let current_merit = if unjudged {
                        None
                    } else if uses_direct_device_correction {
                        self.direct_operating_point_residual_norm(
                            &circuit,
                            &matrix,
                            &new_solution,
                            &correction_rhs,
                        )
                    } else {
                        self.residual_inf_norm(&circuit, &mut matrix, &new_solution, &rhs)
                    }
                    .unwrap_or(Value::INFINITY);
                    if let Some((mut search, rollback)) = merit_backtrack.take() {
                        match search.judge(current_merit) {
                            globalization::BacktrackAction::Trial(trial) => {
                                restore_transient_merit_rollback(
                                    &mut circuit,
                                    &mut vbic_snapshot_cache,
                                    &rollback,
                                );
                                new_solution = trial;
                                circuit.enforce_ideal_voltage_constraints_on_side(
                                    &mut new_solution,
                                    step_time,
                                    trial_source_side,
                                )?;
                                nonlinear_state_matches_new_solution = false;
                                merit_backtrack = Some((search, rollback));
                                total_merit_nanos += merit_phase_start.elapsed().as_nanos();
                                total_merit_trials += 1;
                                continue;
                            }
                            globalization::BacktrackAction::Accept => {}
                        }
                    } else if let Some(base_rollback) = last_stamped_rollback.as_ref()
                        && ((circuit.has_xyce_core_inductors()
                            && current_merit.is_finite()
                            && last_stamped_merit.is_finite()
                            && current_merit > 1.0
                            && current_merit > last_stamped_merit)
                            || globalization::NewtonMeritBacktrack::step_needs_globalization(
                                last_stamped_merit,
                                current_merit,
                            )
                            // Once a repeated cycle is observed, retain the
                            // decrease obtained by damping. Otherwise the next
                            // raw step can discard it and restart the cycle.
                            || (merit_cycle_detected && current_merit > 1.0
                                && last_stamped_merit.is_finite()
                                && current_merit >= last_stamped_merit))
                    {
                        log::debug!(
                            "Newton merit backtrack engaged at t={:.6e}, dt={:.3e}: residual {:.3e} -> {:.3e}",
                            t,
                            dt,
                            last_stamped_merit,
                            current_merit,
                        );
                        let (search, trial) = globalization::NewtonMeritBacktrack::engage(
                            &last_stamped_iterate,
                            last_stamped_merit,
                            &new_solution,
                            current_merit,
                        );
                        let rollback = base_rollback.clone();
                        restore_transient_merit_rollback(
                            &mut circuit,
                            &mut vbic_snapshot_cache,
                            &rollback,
                        );
                        new_solution = trial;
                        circuit.enforce_ideal_voltage_constraints_on_side(
                            &mut new_solution,
                            step_time,
                            trial_source_side,
                        )?;
                        nonlinear_state_matches_new_solution = false;
                        merit_backtrack = Some((search, rollback));
                        total_merit_nanos += merit_phase_start.elapsed().as_nanos();
                        total_merit_trials += 1;
                        continue;
                    }
                    std::mem::swap(&mut penultimate_stamped_iterate, &mut last_stamped_iterate);
                    last_stamped_iterate.clone_from(&new_solution);
                    last_stamped_merit = current_merit;
                    capture_transient_merit_rollback(
                        &circuit,
                        &vbic_snapshot_cache,
                        classic_mos_only,
                        &mut last_stamped_rollback,
                    );
                    total_merit_nanos += merit_phase_start.elapsed().as_nanos();
                }

                if let Some(status) = xyce_nox_status.as_mut() {
                    let (residual_inf_norm, residual_l2_norm) =
                        if let Some(correction) = direct_correction_rhs {
                            direct_xyce_dae_norms(correction)
                        } else {
                            stamp_trial_or_reject!(
                                matrix
                                    .raw_residual_norms(&new_solution, &rhs)
                                    .map_err(SimulationError::from)
                            )
                        };
                    let device_converged = core_trial_converged(&circuit)
                        && !circuit.stands_on_a_rate_limit_line()
                        && (!enforce_device_convergence
                            || !circuit.has_nonlinear_devices()
                            || circuit
                                .nonlinear_converged(self.transient_device_convergence_criteria()));
                    let behavioral_converged = stamp_trial_or_reject!(
                        circuit
                            .behavioral_linearizations_converged(
                                &new_solution,
                                step_time,
                                self.voltage_reltol(),
                                self.voltage_abstol(),
                                self.current_abstol(),
                            )
                            .map_err(SimulationError::from)
                    );
                    let decision = status.evaluate(
                        nox_status::XyceNoxSample {
                            iteration: _iter,
                            residual_inf_norm,
                            residual_l2_norm,
                            weighted_update_norm: xyce_weighted_update_norm,
                            device_converged,
                        },
                        self.transient_nonlinear_deltaxtol(),
                        self.transient_nonlinear_rhstol(),
                    );
                    match decision {
                        nox_status::XyceNoxDecision::Accepted { test, return_code }
                            if behavioral_converged =>
                        {
                            nonlinear_iterations = _iter;
                            log::trace!(
                                "Xyce transient NOX accepted t={:.6e}, dt={:.3e}, iter={}, test={}, code={}",
                                step_time,
                                dt,
                                _iter,
                                test,
                                return_code,
                            );
                            converged = true;
                            break;
                        }
                        nox_status::XyceNoxDecision::Accepted { .. } => {
                            // Behavioral expressions use an internal affine
                            // linearization that must agree at the candidate
                            // before any positive NOX status can be committed.
                            if _iter >= tran_max_iterations {
                                break;
                            }
                        }
                        nox_status::XyceNoxDecision::Failed { test, return_code } => {
                            log::trace!(
                                "Xyce transient NOX rejected t={:.6e}, dt={:.3e}, iter={}, test={}, code={}",
                                step_time,
                                dt,
                                _iter,
                                test,
                                return_code,
                            );
                            break;
                        }
                        nox_status::XyceNoxDecision::Continue => {}
                    }
                }

                // Solve and check convergence
                #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
                circuit.hold_solved_module_charges();
                let newton_solve_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                // Xyce's DampedNewton linear system solves for a Newton search
                // direction on every topology. Capacitors, inductors, promoted
                // BJTs, and the direct Xyce DAE path also require increments to
                // retain small physical currents through large companion terms.
                let solve_produces_correction = uses_direct_device_correction
                    || transient_newton_uses_correction_form(
                        direct_correction_rhs.is_some(),
                        uses_inductor_correction,
                        uses_xyce_damped_solver,
                    );
                let mut solved_weighted_correction_norm = None;
                // The extended solves are the sparse path's.
                let prefer_dense_solver = prefer_dense_solver && !matrix.extends_unsettled_solves();
                let solve_result: Result<(), rspice_matrix::SolverError> = if let Some(direct_rhs) =
                    direct_correction_rhs
                {
                    if prefer_dense_solver {
                        matrix.solve_dense(direct_rhs).map(|solution| {
                            linear_solution = solution;
                        })
                    } else if let Some(load) = network_load.as_mut().filter(|_| loads_network) {
                        load.solve(
                            self,
                            &circuit,
                            &mut matrix,
                            direct_rhs,
                            &mut linear_solution,
                        )
                    } else {
                        Self::solve_transient_newton_iteration(
                            &mut matrix,
                            direct_rhs,
                            &mut linear_solution,
                            !circuit.nports.is_empty(),
                        )
                    }
                    .map(|()| {
                        solved_weighted_correction_norm = self
                            .transient_newton_weighted_correction_norm(
                                &linear_solution,
                                transient_newton_update_weights.as_deref(),
                            );
                        for (correction, &iterate) in linear_solution.iter_mut().zip(&new_solution)
                        {
                            *correction += iterate;
                        }
                    })
                } else if solve_produces_correction {
                    matrix
                        .correction_rhs_into(&rhs, &new_solution, &mut correction_rhs)
                        .and_then(|()| {
                            if uses_inductor_correction {
                                circuit.stabilize_inductor_transient_correction_rhs(
                                    &mut correction_rhs,
                                    &new_solution,
                                    dt,
                                    &coeff,
                                );
                            }
                            if circuit.has_xyce_core_inductors() {
                                circuit.overwrite_xyce_core_transient_correction_rhs(
                                    &mut correction_rhs,
                                    xyce_one_step_order2,
                                    xyce_static_history.as_deref(),
                                );
                            }
                            if prefer_dense_solver {
                                linear_solution = matrix.solve_dense(&correction_rhs)?;
                            } else {
                                Self::solve_transient_newton_iteration(
                                    &mut matrix,
                                    &correction_rhs,
                                    &mut linear_solution,
                                    !circuit.nports.is_empty(),
                                )?;
                            }
                            solved_weighted_correction_norm = self
                                .transient_newton_weighted_correction_norm(
                                    &linear_solution,
                                    transient_newton_update_weights.as_deref(),
                                );
                            Self::add_iterate(&mut linear_solution, &new_solution);
                            Ok(())
                        })
                } else if prefer_dense_solver {
                    matrix.solve_dense(&rhs).map(|solution| {
                        linear_solution = solution;
                    })
                } else {
                    Self::solve_transient_newton_iteration(
                        &mut matrix,
                        &rhs,
                        &mut linear_solution,
                        !circuit.nports.is_empty(),
                    )
                };
                if refines_solve && solve_result.is_ok() && !solve_produces_correction {
                    self.refine_newton_solution(&circuit, &mut matrix, &rhs, &mut linear_solution);
                }
                refines_solve = false;
                total_solve_nanos += newton_solve_start.elapsed().as_nanos();

                let postsolve_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                // One additional Newton linear solve was attempted even when
                // factorization fails, matching DampedNewton's terminal
                // one-based `nlStep_` accounting.
                nonlinear_iterations = _iter.saturating_add(1);
                // The public count is one per linearized Newton solve, the
                // unit ngspice reports as "Transient iterations". Merit trials
                // that restamp without solving are not iterations.
                self.record_convergence(|quality| {
                    quality.total_iterations = quality.total_iterations.saturating_add(1);
                });
                match solve_result {
                    Ok(()) => {
                        circuit.next_newton_iterate();
                        let sol = &mut linear_solution;
                        had_solver_candidate = true;
                        // Finite candidates are qualified by device and residual checks.
                        // IMPORTANT: Preserve the newest valid candidate when possible.
                        // If we keep the previous timestep guess here, force-accept can
                        // propagate a stale state and flatten non-source traces.
                        let mut has_bad_values = false;
                        let mut had_nonfinite_solution = false;
                        let mut logged_divergence = false;

                        for (i, v) in sol.iter_mut().enumerate() {
                            if !v.is_finite() {
                                had_nonfinite_solution = true;
                                if !logged_divergence {
                                    log::debug!(
                                        "Transient: Newton divergence at t={:.3e}s, state {}: {:.3e} - reducing timestep",
                                        step_time,
                                        i,
                                        *v
                                    );
                                    logged_divergence = true;
                                }
                                // Non-finite values cannot be used; fall back to prior guess.
                                *v = new_solution[i];
                                has_bad_values = true;
                            }
                        }

                        // Evaluate Xyce's update norm before RSpice's optional
                        // component-wise recovery clipping. A clipped step is
                        // a globalization aid, not evidence that the raw
                        // Newton correction is small. Native/ngspice modes
                        // retain their established post-limiting nodal test.
                        // NOX evaluates the unsolved predictor as iteration
                        // zero; this loop's first post-solve candidate is
                        // therefore nonlinear iteration one.
                        let raw_weighted_update_norm = select_xyce_transient_update_norm(
                            uses_xyce_damped_solver,
                            solved_weighted_correction_norm,
                            || {
                                self.transient_newton_weighted_update_norm(
                                    &new_solution,
                                    sol,
                                    transient_newton_update_weights.as_deref(),
                                )
                            },
                        );

                        if conservative_limiting_active && !junction_owns_steps {
                            // Trust-region damping is critical for stiff semiconductor
                            // nonlinearities, but it should not throttle linear decks or
                            // break ideal voltage-source equations by independently clipping
                            // their driven output nodes after each linear solve.
                            let damped = Self::limit_transient_node_voltage_updates(
                                sol,
                                &new_solution,
                                num_nodes,
                                iteration_delta_limit,
                                &force_accept_protected_nodes,
                            );
                            if damped {
                                circuit.enforce_ideal_voltage_constraints_on_side(
                                    sol,
                                    step_time,
                                    trial_source_side,
                                )?;
                            }
                            Self::clip_ideal_output_common_modes(
                                &solution,
                                sol,
                                iteration_delta_limit,
                                &ideal_output_pairs,
                            );
                        }

                        // If this Newton step was numerically bad, keep the sanitized
                        // candidate and continue Newton iterations.
                        if has_bad_values {
                            if _iter == 0 && globalization_active {
                                let seed_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                                last_stamped_iterate.clone_from(&new_solution);
                                last_stamped_merit = if uses_direct_device_correction {
                                    self.direct_operating_point_residual_norm(
                                        &circuit,
                                        &matrix,
                                        &last_stamped_iterate,
                                        &correction_rhs,
                                    )
                                } else {
                                    self.residual_inf_norm(
                                        &circuit,
                                        &mut matrix,
                                        &last_stamped_iterate,
                                        &rhs,
                                    )
                                }
                                .unwrap_or(Value::INFINITY);
                                capture_transient_merit_rollback(
                                    &circuit,
                                    &vbic_snapshot_cache,
                                    classic_mos_only,
                                    &mut last_stamped_rollback,
                                );
                                total_merit_nanos += seed_start.elapsed().as_nanos();
                            }
                            if uses_xyce_nox_status {
                                xyce_weighted_update_norm =
                                    xyce_nox_recovered_update_norm(had_nonfinite_solution, || {
                                        self.transient_newton_weighted_update_norm(
                                            &new_solution,
                                            sol,
                                            transient_newton_update_weights.as_deref(),
                                        )
                                    });
                            }
                            new_solution.copy_from_slice(sol);
                            nonlinear_state_matches_new_solution = false;
                            continue;
                        }

                        if uses_xyce_damped_solver {
                            // DampedNewton checks the corrected candidate, not
                            // the predictor, and obtains its RHS norms from a
                            // fresh full Newton-mode assembly at that
                            // candidate. Keep this restamp separate from the
                            // StaticProbe acceptance helper: generated devices
                            // must observe the same evaluation mode as the
                            // canonical Xyce Newton loop.
                            new_solution.copy_from_slice(sol);
                            stamp_trial_or_reject!(self
                                .stamp_transient_system_with_generated_mode(
                                    &mut circuit,
                                    &mut matrix,
                                    &mut rhs,
                                    &new_solution,
                                    step_time,
                                    dt,
                                    &transient_system_context,
                                    &mut vbic_snapshot_cache,
                                    true,
                                    residual::CoreEvaluation::NewCandidate,
                                    0.0,
                                    crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited,
                                    uses_direct_device_correction.then_some(&mut correction_rhs),
                                ));
                            nonlinear_state_matches_new_solution = true;
                            let (residual_inf_norm, residual_l2_norm) = if uses_direct_xyce_dae {
                                let vectors = xyce_direct_vectors.as_mut().expect(
                                    "direct Xyce DAE vectors are allocated for the gated path",
                                );
                                circuit
                                    .load_direct_xyce_level2_core_dae_on_side(
                                        &new_solution,
                                        step_time,
                                        0.0,
                                        vectors,
                                        transient_system_context.source_time_side,
                                    )
                                    .map_err(SimulationError::Circuit)?;
                                let previous_q =
                                    xyce_direct_accepted_q.as_deref().ok_or_else(|| {
                                        SimulationError::Circuit(
                                            "direct Xyce accepted Q history is missing".into(),
                                        )
                                    })?;
                                let order = if xyce_one_step_order2 {
                                    XyceOneStepOrder::Second
                                } else {
                                    XyceOneStepOrder::First
                                };
                                let direct_rhs = stamp_trial_or_reject!(
                                    xyce_direct_workspace
                                        .as_mut()
                                        .expect(
                                            "direct Xyce DAE workspace is allocated for the gated path",
                                        )
                                        .form_correction_rhs(
                                            vectors,
                                            previous_q,
                                            xyce_direct_static_history.as_deref(),
                                            dt,
                                            order,
                                        )
                                        .map_err(direct_dae_correction_error)
                                );
                                direct_xyce_dae_norms(direct_rhs)
                            } else if uses_direct_device_correction {
                                direct_xyce_dae_norms(&correction_rhs)
                            } else {
                                stamp_trial_or_reject!(
                                    matrix
                                        .raw_residual_norms(&new_solution, &rhs)
                                        .map_err(SimulationError::from)
                                )
                            };
                            let device_converged = core_trial_converged(&circuit)
                                && !circuit.stands_on_a_rate_limit_line()
                                && (!enforce_device_convergence
                                    || !circuit.has_nonlinear_devices()
                                    || circuit.nonlinear_converged(
                                        self.transient_device_convergence_criteria(),
                                    ));
                            let behavioral_converged = stamp_trial_or_reject!(
                                circuit
                                    .behavioral_linearizations_converged(
                                        &new_solution,
                                        step_time,
                                        self.voltage_reltol(),
                                        self.voltage_abstol(),
                                        self.current_abstol(),
                                    )
                                    .map_err(SimulationError::from)
                            );
                            let decision = xyce_damped_status
                                .as_mut()
                                .expect("Xyce DampedNewton status is initialized for this path")
                                .evaluate(
                                    damped_status::XyceDampedSample {
                                        newton_step: _iter.saturating_add(1),
                                        residual_inf_norm,
                                        residual_l2_norm,
                                        weighted_update_norm: raw_weighted_update_norm
                                            .unwrap_or(Value::INFINITY),
                                        device_converged,
                                        inner_device_converged: true,
                                        linear_solve_ok: true,
                                        linear_solve_nan: false,
                                    },
                                    self.transient_nonlinear_deltaxtol(),
                                    self.transient_nonlinear_rhstol(),
                                );
                            match decision {
                                damped_status::XyceDampedDecision::Accepted { .. }
                                    if behavioral_converged =>
                                {
                                    converged = true;
                                    total_postsolve_nanos +=
                                        postsolve_phase_start.elapsed().as_nanos();
                                    break;
                                }
                                damped_status::XyceDampedDecision::Accepted { .. }
                                    if _iter.saturating_add(1) >= tran_max_iterations =>
                                {
                                    total_postsolve_nanos +=
                                        postsolve_phase_start.elapsed().as_nanos();
                                    break;
                                }
                                damped_status::XyceDampedDecision::Failed { .. } => {
                                    total_postsolve_nanos +=
                                        postsolve_phase_start.elapsed().as_nanos();
                                    break;
                                }
                                damped_status::XyceDampedDecision::Accepted { .. }
                                | damped_status::XyceDampedDecision::Continue => {}
                            }
                            system_matches_new_solution = xyce_damped_status_load_is_newton_load;
                            total_postsolve_nanos += postsolve_phase_start.elapsed().as_nanos();
                            continue;
                        }

                        if is_strictly_linear_transient && !uses_inductor_correction {
                            // An absolute solve is exact for an ordinary linear
                            // deck once it has settled. A correction-form inductive
                            // solve has its residual tested below, and one that
                            // was not loaded in one pass runs the normal fixed-
                            // point/status check too, so a second small correction
                            // can remove forward error from an ill-conditioned
                            // companion row.
                            new_solution.copy_from_slice(sol);
                            if self.newton_solve_settled(&circuit, &mut matrix, &new_solution) {
                                converged = true;
                                break;
                            }
                            total_postsolve_nanos += postsolve_phase_start.elapsed().as_nanos();
                            continue;
                        }

                        if uses_xyce_nox_status {
                            // Xyce evaluates the newly solved candidate on the
                            // next status-test pass, after restamping its true
                            // nonlinear residual. This is nonlinear iteration
                            // `_iter + 1`, including the MAXSTEP candidate.
                            new_solution.copy_from_slice(sol);
                            nonlinear_state_matches_new_solution = false;
                            xyce_weighted_update_norm = raw_weighted_update_norm;
                            total_postsolve_nanos += postsolve_phase_start.elapsed().as_nanos();
                            continue;
                        }

                        let mut update_converged_for_acceptance = self
                            .transient_newton_update_convergence_met(
                                &new_solution,
                                sol,
                                num_nodes,
                                transient_newton_update_weights.as_deref(),
                                _iter.saturating_add(1),
                            );
                        // The system a linear circuit solved is the one its
                        // answer is held to.
                        update_converged_for_acceptance |=
                            is_strictly_linear_transient && loads_network;
                        if let Some(load) = bsim4_load.as_mut().filter(|_| loads_bsim4) {
                            update_converged_for_acceptance =
                                load.update_ends_iteration(update_converged_for_acceptance, || {
                                    self.transient_newton_update_norm(
                                        &new_solution,
                                        sol,
                                        num_nodes,
                                        None,
                                    )
                                });
                        }
                        if _iter == 0 && globalization_active && !update_converged_for_acceptance {
                            // The circuit still holds the first stamped
                            // iterate here. Capture its rollback state only
                            // after the solve proves that another Newton step
                            // is required.
                            let seed_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                            last_stamped_iterate.clone_from(&new_solution);
                            last_stamped_merit = self
                                .residual_inf_norm(
                                    &circuit,
                                    &mut matrix,
                                    &last_stamped_iterate,
                                    &rhs,
                                )
                                .unwrap_or(Value::INFINITY);
                            capture_transient_merit_rollback(
                                &circuit,
                                &vbic_snapshot_cache,
                                classic_mos_only,
                                &mut last_stamped_rollback,
                            );
                            total_merit_nanos += seed_start.elapsed().as_nanos();
                        }
                        // CRITICAL: Update new_solution BEFORE checking device convergence
                        // Otherwise, BJT vbe/vbc are based on old guess, not new solve
                        new_solution.copy_from_slice(sol);
                        nonlinear_state_matches_new_solution = false;

                        // Update nonlinear device state to new solution for accurate convergence check
                        let postsolve_update_start =
                            DiagnosticTimer::start(diagnostic_timing_enabled);
                        let mut fused_device_converged = None;
                        if (circuit.has_nonlinear_devices() || loads_network)
                            && !nonlinear_state_matches_new_solution
                        {
                            if let Some(load) = bsim4_load.as_mut().filter(|_| loads_bsim4) {
                                load.evaluate(
                                    &mut circuit,
                                    &bsim4_history,
                                    self.transient_device_convergence_criteria(),
                                    &new_solution,
                                );
                                fused_device_converged = Some(load.devices_converged());
                            } else if let Some(load) =
                                network_load.as_mut().filter(|_| loads_network)
                            {
                                stamp_trial_or_reject!(
                                    load.evaluate(
                                        &mut circuit,
                                        DeviceHistories {
                                            bjt: &bjt_history,
                                            diode: &diode_history,
                                            mosfet: &mosfet_history,
                                            vdmos: &vdmos_history,
                                        },
                                        enforce_device_convergence
                                            .then(|| self.transient_device_convergence_criteria()),
                                        &new_solution,
                                    )
                                );
                                let rests = load.devices_converged();
                                // An iterate at the solution ends the step
                                // before the next one shows that it stands.
                                // One solved over the factors of another is
                                // judged by its distance alone.
                                let kept_factors = load.solved_over_kept_factors();
                                let solved = enforce_device_convergence
                                    && (kept_factors
                                        || !(update_converged_for_acceptance && rests))
                                    && load.is_solved(self, &circuit, &mut matrix);
                                update_converged_for_acceptance &= !kept_factors;
                                update_converged_for_acceptance |= solved;
                                fused_device_converged = Some(rests || solved);
                            } else {
                                self.update_transient_nonlinear_devices(
                                    &mut circuit,
                                    matrix.team(),
                                    &new_solution,
                                )?;
                            }
                            nonlinear_state_matches_new_solution = true;
                        }
                        total_postsolve_update_nanos += postsolve_update_start.elapsed().as_nanos();

                        let postsolve_convergence_start =
                            DiagnosticTimer::start(diagnostic_timing_enabled);
                        let mut device_converged = core_trial_converged(&circuit)
                            && (!enforce_device_convergence
                                || !circuit.has_nonlinear_devices()
                                || fused_device_converged.unwrap_or_else(|| {
                                    circuit.nonlinear_converged(
                                        self.transient_device_convergence_criteria(),
                                    )
                                }));
                        // This is RSpice's consistency check for its internal
                        // behavioral-expression linearization, not a device
                        // `isConverged` flag controlled by Xyce's
                        // ENFORCEDEVICECONV status test.
                        let mut behavioral_converged =
                            if let Some(load) = network_load.as_ref().filter(|_| loads_network) {
                                load.behavioral_converged()
                            } else {
                                stamp_trial_or_reject!(
                                    circuit
                                        .behavioral_linearizations_converged(
                                            &new_solution,
                                            step_time,
                                            self.voltage_reltol(),
                                            self.voltage_abstol(),
                                            self.current_abstol(),
                                        )
                                        .map_err(SimulationError::from)
                                )
                            };
                        let mut residual_converged_for_acceptance = false;
                        total_postsolve_convergence_nanos +=
                            postsolve_convergence_start.elapsed().as_nanos();
                        if update_converged_for_acceptance
                            && device_converged
                            && behavioral_converged
                        {
                            let residual_proof_preserves_device_state = loads_bsim4
                                || loads_network
                                || circuit.has_classic_mos_only_transient_nonlinearity();
                            // A direct solve only makes the candidate satisfy
                            // the system linearized at the previous iterate.
                            // Acceptance must use the true nonlinear residual:
                            // restamp every otherwise-converged candidate at
                            // its own state before applying the solver's
                            // residual criterion.
                            let postsolve_residual_start =
                                DiagnosticTimer::start(diagnostic_timing_enabled);
                            circuit.request_mixed_inspection_record(timestep.hard_min_dt());
                            residual_converged_for_acceptance = if let Some(load) =
                                bsim4_load.as_mut().filter(|_| loads_bsim4)
                            {
                                stamp_trial_or_reject!(load.residual_converged(
                                    self,
                                    &mut circuit,
                                    &mut matrix,
                                    &mut rhs,
                                    &mut correction_rhs,
                                    &new_solution,
                                    step_time,
                                    &transient_system_context,
                                ))
                            } else if let Some(load) =
                                network_load.as_mut().filter(|_| loads_network)
                            {
                                stamp_trial_or_reject!(load.residual_converged(
                                    self,
                                    &mut circuit,
                                    &mut matrix,
                                    &mut rhs,
                                    &mut correction_rhs,
                                    &new_solution,
                                    step_time,
                                    &transient_system_context,
                                ))
                            } else {
                                stamp_trial_or_reject!(self.transient_nonlinear_residual_converged(
                                    &mut circuit,
                                    &mut matrix,
                                    &mut rhs,
                                    &new_solution,
                                    step_time,
                                    dt,
                                    &residual::TransientSystemContext {
                                        #[cfg(feature = "veriloga")]
                                        abort,
                                        bjt_phase: trial_phase_context,
                                        source_time_side: trial_source_side,
                                        coeff: &coeff,
                                        xyce_one_step,
                                        xyce_one_step_order2,
                                        xyce_static_history: xyce_static_history.as_deref(),
                                        bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                                        bjt_history: &bjt_history,
                                        jfet_history: &jfet_history,
                                        diode_history: &diode_history,
                                        mosfet_history: &mosfet_history,
                                        mosfet_companion_slots: &mosfet_companion_slots,
                                        vdmos_history: &vdmos_history,
                                        vdmos_companion_slots: &vdmos_companion_slots,
                                        b3soi_history: &b3soi_history,
                                        b3soi_zero_first_transient_charge_derivative:
                                            b3soi_first_transient_handoff
                                                && accepted_interval_count == 0
                                                && _iter == 0,
                                        bsim3_history: &bsim3_history,
                                        bsim4_history: &bsim4_history,
                                        suppress_gate_charge,
                                        baseline_diag_gmin: transient_baseline_diag_gmin,
                                        tline_dc_refs: &tline_dc_refs,
                                        coupled_tline_refs: &coupled_tline_refs,
                                        analysis_initial_step,
                                        analysis_final_step,
                                    },
                                    &mut vbic_snapshot_cache,
                                    &mut correction_rhs,
                                ))
                            };
                            // Every load's own residual misses what a solve
                            // lost to the rounding of its pivots.
                            residual_converged_for_acceptance = residual_converged_for_acceptance
                                && self.newton_solve_settled(&circuit, &mut matrix, &new_solution);
                            residual_mixed_inspection = circuit.take_mixed_inspection_record();
                            total_postsolve_residual_nanos +=
                                postsolve_residual_start.elapsed().as_nanos();
                            // A slew on its line refuses every iterate, and no
                            // solve brings one closer.
                            refines_solve = !residual_converged_for_acceptance
                                && !circuit.stands_on_a_rate_limit_line();
                            system_matches_new_solution = failed_proof_stamp_serves_newton
                                && !residual_converged_for_acceptance;
                            // The proof restamp refreshes nonlinear, generated,
                            // behavioral, and XSPICE trial state at the exact
                            // candidate. Re-evaluate convergence afterward so
                            // limiter state advanced by that refresh cannot be
                            // accepted through stale pre-restamp booleans.
                            let postsolve_convergence_start =
                                DiagnosticTimer::start(diagnostic_timing_enabled);
                            if !residual_proof_preserves_device_state {
                                device_converged = core_trial_converged(&circuit)
                                    && (!enforce_device_convergence
                                        || !circuit.has_nonlinear_devices()
                                        || circuit.nonlinear_converged(
                                            self.transient_device_convergence_criteria(),
                                        ));
                                behavioral_converged = stamp_trial_or_reject!(
                                    circuit
                                        .behavioral_linearizations_converged(
                                            &new_solution,
                                            step_time,
                                            self.voltage_reltol(),
                                            self.voltage_abstol(),
                                            self.current_abstol(),
                                        )
                                        .map_err(SimulationError::from)
                                );
                            }
                            if _iter == 0
                                && globalization_active
                                && !residual_converged_for_acceptance
                            {
                                // The restamp replaced the first iterate's
                                // linearization. If the candidate still needs
                                // another Newton correction, make this
                                // restamped candidate the globalization base;
                                // accepted one-solve points avoid both merit
                                // matrix-vector products entirely.
                                // On a line it has no merit; see above.
                                last_stamped_iterate.clone_from(&new_solution);
                                last_stamped_merit = (!circuit.stands_on_a_rate_limit_line())
                                    .then(|| {
                                        self.residual_inf_norm(
                                            &circuit,
                                            &mut matrix,
                                            &last_stamped_iterate,
                                            &rhs,
                                        )
                                    })
                                    .flatten()
                                    .unwrap_or(Value::INFINITY);
                                capture_transient_merit_rollback(
                                    &circuit,
                                    &vbic_snapshot_cache,
                                    classic_mos_only,
                                    &mut last_stamped_rollback,
                                );
                            }
                            total_postsolve_convergence_nanos +=
                                postsolve_convergence_start.elapsed().as_nanos();
                        }
                        total_postsolve_nanos += postsolve_phase_start.elapsed().as_nanos();

                        if update_converged_for_acceptance
                            && device_converged
                            && behavioral_converged
                            && residual_converged_for_acceptance
                        {
                            converged = true;
                            break;
                        }
                    }
                    Err(e) => {
                        had_solver_candidate = false;
                        log::debug!(
                            "Transient solve failed at t={:.6e}, dt={:.3e}: {}",
                            step_time,
                            dt,
                            e
                        );
                        break;
                    }
                }
            }

            circuit.end_newton_solve();

            let postloop_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            if !converged {
                // The retry count describes rejected timestep attempts, not
                // every failed pass through plain Newton. GMIN continuation
                // can still recover this same candidate and send it through
                // the ordinary LTE decision below, so retain only a local
                // ordinal until every in-step nonlinear rescue has failed.
                let nonlinear_failure_ordinal = retry_count.saturating_add(1);

                // Which criterion failed, for a verbose run's solver trace. A
                // rejected attempt is normal timestep control, so this is not
                // a warning: the run's statistics carry the count. Checking
                // the criteria again costs a residual evaluation, so it runs
                // only when the line is wanted.
                if log::log_enabled!(log::Level::Debug) {
                    let v_conv =
                        self.node_voltage_convergence_met(&solution, &new_solution, num_nodes);
                    let d_conv = core_trial_converged(&circuit)
                        && (!enforce_device_convergence
                            || !circuit.has_nonlinear_devices()
                            || circuit
                                .nonlinear_converged(self.transient_device_convergence_criteria()));
                    let r_conv = self.transient_residual_convergence_met(
                        &circuit,
                        &mut matrix,
                        &new_solution,
                        &rhs,
                        xyce_one_step_order2,
                        xyce_static_history.as_deref(),
                    );
                    let max_dv = Self::max_abs_delta_prefix(&solution, &new_solution, num_nodes);
                    let update_norm = self.transient_newton_update_norm(
                        &solution,
                        &new_solution,
                        num_nodes,
                        transient_newton_update_weights.as_deref(),
                    );
                    log::debug!(
                        "Newton non-converge at t={:.6e}, dt={:.3e}: voltage_conv={}, device_conv={}, residual_conv={}, update_norm={:.3e}, max_dv={:.3e}, iter={}",
                        t,
                        dt,
                        v_conv,
                        d_conv,
                        r_conv,
                        update_norm,
                        max_dv,
                        total_step_attempts
                    );
                }

                // Gmin-continuation rescue: a knife edge in the static
                // nonlinearity repeats at every dt, so the cut cascade
                // cannot fix it. Deform the step's system with diagonal
                // shunts, converge, and track the solution back to the
                // genuine system (transient/rescue.rs). A success flows
                // into the normal LTE acceptance machinery below.
                // GMIN continuation deforms only the nodal equations.  A
                // pure Xyce LEVEL=1 Core deck has no semiconductor junction
                // to regularize, so applying the deformation would accept a
                // different magnetic branch and leave a persistent endpoint
                // error.  LEVEL=2 Core retains the general rescue path because
                // its constitutive trial can still require globalization.
                let xyce_level1_core_only = numerical.nonlinear == NonlinearPolicy::Xyce
                    && circuit.has_only_xyce_core_inductors()
                    && !circuit.has_xyce_core_level2();
                if nonlinear_failure_ordinal >= TRANSIENT_GMIN_RESCUE_MIN_RETRIES
                    // Xyce returns a failed transient DampedNewton/NOX solve
                    // directly to StepErrorControl. RSpice's post-solver GMIN
                    // deformation is not part of that path; under ERROPTION=1
                    // it would additionally replace the exact iteration count
                    // that owns timestep control. Preserve Xyce's /8 retry.
                    && allows_postsolve_gmin_rescue(xyce_iteration_error_control)
                    && !xyce_level1_core_only
                    && !uses_direct_xyce_dae
                    && circuit.has_nonlinear_devices()
                    && let Some(rescued) = rescued_or_rejected_nonfinite(self
                        .rescue_transient_step_with_gmin_continuation(
                        &mut circuit,
                        &mut matrix,
                        &mut rhs,
                        &solution,
                        step_time,
                        dt,
                        &residual::TransientSystemContext {
                            #[cfg(feature = "veriloga")]
                            abort,
                            bjt_phase: trial_phase_context,
                            source_time_side: trial_source_side,
                            coeff: &coeff,
                            xyce_one_step,
                            xyce_one_step_order2,
                            xyce_static_history: xyce_static_history.as_deref(),
                            bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                            bjt_history: &bjt_history,
                            jfet_history: &jfet_history,
                            diode_history: &diode_history,
                            mosfet_history: &mosfet_history,
                            mosfet_companion_slots: &mosfet_companion_slots,
                            vdmos_history: &vdmos_history,
                            vdmos_companion_slots: &vdmos_companion_slots,
                            b3soi_history: &b3soi_history,
                            b3soi_zero_first_transient_charge_derivative: false,
                            bsim3_history: &bsim3_history,
                            bsim4_history: &bsim4_history,
                            suppress_gate_charge,
                            baseline_diag_gmin: transient_baseline_diag_gmin,
                            tline_dc_refs: &tline_dc_refs,
                            coupled_tline_refs: &coupled_tline_refs,
                            analysis_initial_step,
                            analysis_final_step,
                        },
                        &mut vbic_snapshot_cache,
                        abort,
                    ))?
                {
                    log::debug!(
                        "Transient gmin-continuation rescue converged at t={:.6e}, dt={:.3e} (retry {})",
                        t,
                        dt,
                        nonlinear_failure_ordinal,
                    );
                    new_solution = rescued;
                    nonlinear_state_matches_new_solution = true;
                    had_solver_candidate = true;
                    converged = true;
                }
            }

            // Free-running ngspice cuts the step where Newton fails. A
            // target-only grid cannot take that cut. Try one merit search
            // at the original order and interval before restarting at order
            // one, where repeated Newton solves can exhaust the retry budget.
            // A paired grid supplies its own replay intervals.
            if !converged
                && !merit_globalization_retry
                && (numerical.nonlinear == NonlinearPolicy::Native
                    || (numerical.nonlinear == NonlinearPolicy::Ngspice
                        && locked_grid.is_some()
                        && locked_step_sizes.is_none()
                        && retry_count == 0))
                && !is_strictly_linear_transient
                && circuit.has_nonlinear_devices()
            {
                // Spectre-style fallback: retry the same step, order and
                // timestep with the merit-gated globalization before the
                // timestep is cut.
                total_failed_attempts += 1;
                total_merit_retries += 1;
                merit_retry_pending = true;
                restore_rejected_transient_nonlinear_state!();
                total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
                continue;
            }

            if !converged {
                retry_count = retry_count.saturating_add(1);
                if lte_estimator.uses_accepted_solution_reference() {
                    xyce_step_failure_count = xyce_step_failure_count.saturating_add(1);
                }
                self.record_convergence(|quality| quality.record_timestep_reduction());
                let recovery_order = if lte_estimator.uses_accepted_solution_reference() {
                    xyce_min_order
                } else {
                    order_after_restart
                };
                trap_order = xyce_rejected_attempt_order(
                    xyce_iteration_error_control,
                    step_trap_order,
                    recovery_order,
                );
                total_failed_attempts += 1;
                if self.node_voltage_convergence_met(&solution, &new_solution, num_nodes) {
                    // Voltage settled but a device/residual criterion held the
                    // point back — the interesting bucket for criteria tuning.
                    if core_trial_converged(&circuit)
                        && (!enforce_device_convergence
                            || !circuit.has_nonlinear_devices()
                            || circuit
                                .nonlinear_converged(self.transient_device_convergence_criteria()))
                    {
                        failed_residual_only += 1;
                    } else {
                        failed_device_conv += 1;
                    }
                } else {
                    failed_voltage_conv += 1;
                }
                // Diagnostic logging for debugging timestep issues
                if total_step_attempts < 100 || total_step_attempts.is_multiple_of(10000) {
                    log::debug!(
                        "Newton non-convergence at t={:.3e}s, step_attempt={}, dt={:.3e}s, reducing to {:.3e}s",
                        t,
                        total_step_attempts,
                        dt,
                        Self::nonconvergence_retry_timestep(dt, max_step)
                    );
                }

                // Grid-locked steps never change dt and never force-accept:
                // the dt-preserving Newton retries above (junction limiting,
                // gmin rescue) are the whole recovery budget, and exhausting
                // it fails the run with the offending grid time — committing
                // a non-converged point would poison the locked trajectory.
                if locked_grid.is_some() {
                    // A paired reference schedule may request one hidden
                    // trial at the controller's larger proposal before the
                    // recorded accepted interval. A failed hidden trial is
                    // expected: restore its state and land on the scheduled
                    // interval on the next pass instead of consuming the
                    // locked retry budget against the same hidden candidate.
                    if locked_replay_hidden_attempt {
                        if let Some(&scheduled_dt) = locked_step_sizes
                            .as_ref()
                            .and_then(|steps| steps.get(locked_cursor))
                            && scheduled_dt.is_finite()
                            && scheduled_dt > 0.0
                        {
                            timestep.force_step(scheduled_dt);
                        }
                        restore_rejected_transient_nonlinear_state!();
                        total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
                        continue;
                    }
                    // A step that fails across a threshold the search splits
                    // at is the search's to cut, as a candidate it read
                    // would be; a cut is not a retry.
                    if splits_switch_thresholds
                        && switch_crossings.fail(
                            &circuit,
                            (t, &solution),
                            (step_time, &new_solution),
                            timestep.hard_min_dt().max(1.0e-9 * dt),
                        )
                    {
                        retry_count = retry_count.saturating_sub(1);
                        trap_order =
                            Self::trapezoidal_order_after_timestep_control_reject(step_trap_order);
                        restore_rejected_transient_nonlinear_state!();
                        total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
                        continue;
                    }
                    if retry_count >= LOCKED_MAX_RETRIES {
                        log::error!(
                            "Grid-locked step to t={:.12e}s (dt={:.3e}) failed Newton after {} retries",
                            step_time,
                            dt,
                            retry_count
                        );
                        let error = annotate_terminal_convergence_failure(
                            &circuit,
                            SimulationError::ConvergenceFailed(total_step_attempts),
                            step_time,
                            dt.max(timestep.hard_min_dt()),
                            &result.digital_traces,
                        );
                        let error = exhausted_step_failure(
                            error,
                            attempt_rejected_nonfinite_trial,
                            nonfinite_trial_failure.take(),
                        );
                        return Err(error);
                    }
                    restore_rejected_transient_nonlinear_state!();
                    total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
                    continue;
                }

                // Match ngspice's non-convergence recovery: retry at one eighth
                // of the rejected timestep, unless a force-accept cooldown is
                // temporarily holding dt steady to avoid ping-pong.
                if xyce_iteration_error_control {
                    timestep.force_step(xyce_iteration_retry_timestep(
                        dt,
                        timestep.hard_min_dt(),
                        max_step,
                    ));
                } else if force_accept_cooldown > 0 {
                    // During cooldown, keep timestep at current level (don't
                    // shrink); holding it is the other recovery event the
                    // budget counts.
                    force_accept_cooldown =
                        Self::force_accept_cooldown_after_recovery_event(force_accept_cooldown);
                } else {
                    let retry_dt = Self::apply_retry_timestep_floor(
                        Self::nonconvergence_retry_timestep(dt, max_step),
                        legacy_bjt_retry_floor_dt,
                        dt,
                        max_step,
                    );
                    timestep.force_step(retry_dt);
                }

                // Fail when nonlinear recovery is exhausted:
                // - After MAX_RETRIES attempts (regardless of timestep state), OR
                // - At minimum timestep AND at least MIN_RETRIES_AT_MIN have been tried
                // A rejected Newton iterate is never a publishable circuit solution.
                let at_min_dt = if xyce_iteration_error_control {
                    timestep.is_at_minimum()
                } else {
                    Self::is_at_effective_retry_minimum(&timestep, legacy_bjt_retry_floor_dt)
                };
                let exhausted_retries = retry_count >= MAX_RETRIES;
                let exhausted_at_min = at_min_dt && retry_count >= MIN_RETRIES_AT_MINIMUM_TIMESTEP;
                if exhausted_retries || exhausted_at_min {
                    log::error!(
                        "Transient Newton recovery exhausted at t={:.12e}s (dt={:.3e}, retries={})",
                        step_time,
                        dt,
                        retry_count
                    );
                    let error = annotate_terminal_convergence_failure(
                        &circuit,
                        SimulationError::ConvergenceFailed(total_step_attempts),
                        step_time,
                        dt.max(timestep.hard_min_dt()),
                        &result.digital_traces,
                    );
                    let error = exhausted_step_failure(
                        error,
                        attempt_rejected_nonfinite_trial,
                        nonfinite_trial_failure.take(),
                    );
                    restore_rejected_transient_nonlinear_state!();
                    return Err(error);
                }
                restore_rejected_transient_nonlinear_state!();
                rejected_attempt_nonlinear_state_scratch = rejected_attempt_nonlinear_state.take();
                total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
                continue;
            }

            total_postloop_nanos += postloop_phase_start.elapsed().as_nanos();
            let truncation_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            let first_accepted_transient_step = analysis_first_step_pending
                // Post-livelock-restart warmup: the re-seeded histories need
                // two clean accepted points before the truncation estimators
                // can difference them meaningfully.
                || lte_warmup_skips > 0;
            if analysis_first_step_pending
                && effective_companion_method == IntegrationMethod::BackwardEuler
                && t == 0.0
                && numerical.timestep == TimestepPolicy::Native
                && locked_grid.is_none()
                && !physical_event
                && !landed_device_event
                && (!circuit.capacitors.is_empty() || !circuit.inductors.is_empty())
            {
                let trial = startup::accuracy::FirstInterval {
                    circuit: &circuit,
                    solution: &new_solution,
                    dt,
                    side: trial_source_side,
                    replay_allowed: !at_breakpoint
                        && !has_linear_events
                        && transient_noise.is_none(),
                    gmin: transient_baseline_diag_gmin,
                };
                if let Some(retry_dt) =
                    trial.retry(self, &mut matrix, timestep.hard_min_dt(), abort)?
                {
                    self.record_convergence(|quality| quality.record_timestep_reduction());
                    timestep.force_step(retry_dt);
                    restore_rejected_transient_nonlinear_state!();
                    total_trunc_nanos += truncation_phase_start.elapsed().as_nanos();
                    continue;
                }
            }
            // Xyce OneStep/Gear12 uses ck*WRMS(x_candidate-x_predictor) as
            // its sole compact-device LTE authority.  Its DAE-Q norm is
            // calculated for diagnostics but is not returned by
            // DataStore::WRMS_errorNorm, and it has no ngspice CKTterr walk.
            // Keep every ngspice compact-charge controller out of the Xyce
            // accepted-solution path; source/device maximum-step contracts
            // and transmission-line limits remain independent below.
            let use_ngspice_charge_truncation =
                Self::uses_ngspice_charge_truncation(&lte_estimator);
            let bjt_truncation_limit =
                if use_ngspice_charge_truncation && !first_accepted_transient_step && has_bjts {
                    let tolerances = NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    };
                    let kept = network_load.as_ref().and_then(|load| {
                        let widths = (
                            bjt_history.accepted_dt_prev,
                            bjt_history.accepted_dt_prev_prev,
                        );
                        let truncation =
                            NgspiceChargeTruncationContext::of(truncation_step, widths, tolerances);
                        load.bipolar_truncation_limit(
                            &new_solution,
                            truncation_step.dt,
                            &bjt_history,
                            truncation.as_ref(),
                        )
                    });
                    kept.unwrap_or_else(|| {
                        Self::bjt_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            step_time,
                            truncation_step,
                            &bjt_history,
                            &vbic_snapshot_cache,
                            tolerances,
                            trial_phase_context,
                        )
                    })
                    .filter(|limit| limit.is_finite() && *limit > 0.0)
                } else {
                    None
                };
            let previous_span = mosfet_history.accepted_dt_prev;
            let interpolation_relative = storage_interpolation_relative.filter(|_| {
                effective_companion_method == IntegrationMethod::Trapezoidal
                    && !first_accepted_transient_step
                    && !at_breakpoint
                    && !breakpoints.crosses_edge_from(t)
            });
            let capacitor_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !circuit.capacitors.is_empty()
            {
                let limit = if shares_capacitor_truncation {
                    Self::shared_capacitor_ngspice_truncation_limit(
                        matrix.team(),
                        &circuit,
                        &new_solution,
                        interpolation_relative.map(|rel| (rel, transient_lte_abstol)),
                        truncation_step,
                        (
                            mosfet_history.accepted_dt_prev,
                            mosfet_history.accepted_dt_prev_prev,
                        ),
                        NgspiceTruncationTolerances {
                            reltol: transient_lte_reltol,
                            current_abstol: self.current_abstol(),
                            charge_abstol: self.charge_abstol(),
                            trtol: self.transient_trtol(),
                        },
                        &mut capacitor_accepted_states_scratch,
                    )
                } else {
                    Self::capacitor_ngspice_truncation_limit(
                        &circuit,
                        &new_solution,
                        interpolation_relative.map(|rel| (rel, transient_lte_abstol)),
                        truncation_step,
                        (
                            mosfet_history.accepted_dt_prev,
                            mosfet_history.accepted_dt_prev_prev,
                        ),
                        NgspiceTruncationTolerances {
                            reltol: transient_lte_reltol,
                            current_abstol: self.current_abstol(),
                            charge_abstol: self.charge_abstol(),
                            trtol: self.transient_trtol(),
                        },
                        Some(&mut capacitor_accepted_states_scratch),
                    )
                };
                capacitor_accepted_states_valid =
                    capacitor_accepted_states_scratch.len() == circuit.capacitors.stamps.len();
                limit.filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let inductor_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !circuit.inductors.is_empty()
            {
                Self::inductor_ngspice_truncation_limit(
                    &circuit,
                    &new_solution,
                    interpolation_relative.map(|rel| (rel, self.current_abstol())),
                    truncation_step,
                    (
                        mosfet_history.accepted_dt_prev,
                        mosfet_history.accepted_dt_prev_prev,
                    ),
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let jfet_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !circuit.jfets.is_empty()
            {
                Self::jfet_ngspice_truncation_limit(
                    &circuit,
                    &new_solution,
                    truncation_step,
                    &jfet_history,
                    suppress_gate_charge,
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let diode_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !circuit.diodes.is_empty()
            {
                let tolerances = NgspiceTruncationTolerances {
                    reltol: transient_lte_reltol,
                    current_abstol: self.current_abstol(),
                    charge_abstol: self.charge_abstol(),
                    trtol: self.transient_trtol(),
                };
                network_load
                    .as_ref()
                    .and_then(|load| {
                        let widths = (
                            diode_history.accepted_dt_prev,
                            diode_history.accepted_dt_prev_prev,
                        );
                        let truncation =
                            NgspiceChargeTruncationContext::of(truncation_step, widths, tolerances);
                        load.diode_truncation_limit(
                            &new_solution,
                            truncation_step.dt,
                            &diode_history,
                            truncation.as_ref(),
                        )
                    })
                    .unwrap_or_else(|| {
                        Self::diode_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &diode_history,
                            tolerances,
                        )
                    })
                    .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let mosfet_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !suppress_gate_charge
                && !circuit.mosfets.is_empty()
            {
                let tolerances = NgspiceTruncationTolerances {
                    reltol: transient_lte_reltol,
                    current_abstol: self.current_abstol(),
                    charge_abstol: self.charge_abstol(),
                    trtol: self.transient_trtol(),
                };
                let loaded = network_load.as_ref().and_then(|load| {
                    load.mosfet_truncation_limit(
                        &new_solution,
                        truncation_step,
                        &mosfet_history,
                        tolerances,
                    )
                });
                let limit = if let Some(limit) = loaded {
                    limit
                } else {
                    Self::mosfet_ngspice_truncation_limit(
                        &circuit,
                        &new_solution,
                        truncation_step,
                        &mosfet_history,
                        tolerances,
                        Some(&mut mosfet_caps_scratch),
                    )
                }
                .filter(|limit| limit.is_finite() && *limit > 0.0);
                mosfet_caps_valid = mosfet_caps_scratch.len() == circuit.mosfets.devices.len();
                limit
            } else {
                None
            };
            let vdmos_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && !circuit.vdmoses.is_empty()
            {
                let tolerances = NgspiceTruncationTolerances {
                    reltol: transient_lte_reltol,
                    current_abstol: self.current_abstol(),
                    charge_abstol: self.charge_abstol(),
                    trtol: self.transient_trtol(),
                };
                let kept = network_load.as_ref().and_then(|load| {
                    let widths = (
                        vdmos_history.accepted_dt_prev,
                        vdmos_history.accepted_dt_prev_prev,
                    );
                    let truncation =
                        NgspiceChargeTruncationContext::of(truncation_step, widths, tolerances);
                    load.vdmos_truncation_limit(
                        &new_solution,
                        truncation_step.dt,
                        &vdmos_history,
                        truncation.as_ref(),
                    )
                });
                kept.unwrap_or_else(|| {
                    Self::vdmos_ngspice_truncation_limit(
                        &circuit,
                        &new_solution,
                        truncation_step,
                        &vdmos_history,
                        tolerances,
                    )
                })
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let b3soi_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && circuit.has_b3soi_devices()
            {
                Self::b3soi_ngspice_truncation_limit(
                    &circuit,
                    &new_solution,
                    truncation_step,
                    &b3soi_history,
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let bsim3_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && circuit.has_bsim3v3_devices()
            {
                Self::bsim3_ngspice_truncation_limit(
                    &circuit,
                    &new_solution,
                    truncation_step,
                    &bsim3_history,
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            let bsim4_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && circuit.has_bsim4v8_devices()
            {
                Self::bsim4_ngspice_truncation_limit(
                    &circuit,
                    bsim4_load.as_mut(),
                    &new_solution,
                    truncation_step,
                    &bsim4_history,
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
            } else {
                None
            };
            // The Verilog-A charge walk belongs here beside the native
            // families, not only in the order trial below: a limit consulted
            // only when the solver is deciding whether to promote to order two
            // never rejects a candidate step and never caps the next one, so
            // an authored charge could hold no authority over the grid at all
            // while a function computing its limit existed.
            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            let veriloga_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && circuit.has_any_veriloga_devices()
            {
                Self::veriloga_ngspice_truncation_limit(
                    &circuit,
                    &new_solution,
                    #[cfg(feature = "veriloga")]
                    truncation::RuntimeChargeWalk {
                        interpolation: interpolation_relative.map(|relative| {
                            truncation::ChargeInterpolation {
                                relative,
                                voltage_abstol: transient_lte_abstol,
                                accepted: &solution,
                                candidate: &new_solution,
                            }
                        }),
                        // Xyce's one-step form weighs the trapezoid outside
                        // the modules, where no `ddt` can leave it by itself.
                        // A probe on a step the run does not take shows
                        // nothing of the one it does.
                        carried: (!xyce_one_step_order2 && !locked_replay_hidden_attempt)
                            .then_some(&mut carried_errors),
                    },
                    truncation_step,
                    mosfet_history.accepted_dt_prev,
                    mosfet_history.accepted_dt_prev_prev,
                    NgspiceTruncationTolerances {
                        reltol: transient_lte_reltol,
                        current_abstol: self.current_abstol(),
                        charge_abstol: self.charge_abstol(),
                        trtol: self.transient_trtol(),
                    },
                )
            } else {
                None
            };
            #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
            let veriloga_truncation_limit: Option<Value> = None;
            // ngspice's CKTtrunc walks the switches too: an ideal switch's
            // control may close on its threshold only geometrically.
            let switch_truncation_limit = if use_ngspice_charge_truncation
                && !first_accepted_transient_step
                && (!circuit.vswitches.is_empty() || !circuit.iswitches.is_empty())
            {
                Self::switch_threshold_truncation_limit(&circuit, &solution, &new_solution, dt)
            } else {
                None
            };
            let device_truncation_limit = Self::min_truncation_limit(
                Self::min_truncation_limit(
                    Self::min_truncation_limit(
                        Self::min_truncation_limit(
                            Self::min_truncation_limit(
                                Self::min_truncation_limit(
                                    Self::min_truncation_limit(
                                        Self::min_truncation_limit(
                                            capacitor_truncation_limit,
                                            inductor_truncation_limit,
                                        ),
                                        bjt_truncation_limit,
                                    ),
                                    jfet_truncation_limit,
                                ),
                                diode_truncation_limit,
                            ),
                            mosfet_truncation_limit,
                        ),
                        vdmos_truncation_limit,
                    ),
                    b3soi_truncation_limit,
                ),
                Self::min_truncation_limit(
                    Self::min_truncation_limit(bsim3_truncation_limit, bsim4_truncation_limit),
                    Self::min_truncation_limit(veriloga_truncation_limit, switch_truncation_limit),
                ),
            );
            let ltra_truncation_limit = if !first_accepted_transient_step {
                Self::ltra_candidate_truncation_limit(&circuit, &new_solution, step_time)
            } else {
                None
            };
            let arriving_wave_limit = circuit
                .tlines
                .iter()
                .filter_map(|line| line.arriving_wave_step_limit(t, dt, self.transient_trtol()))
                .reduce(Value::min);
            let cpl_interpolation_limit = circuit
                .coupled_tlines
                .iter()
                .filter_map(|line| {
                    line.native_interpolation_step_limit(
                        &new_solution,
                        step_time,
                        transient_lte_reltol,
                        transient_lte_abstol,
                    )
                })
                .reduce(Value::min);
            // The activity limit reads a terminal's change across the step as
            // a rate. A zero-duration edge's drive steps at its landing, whose
            // solution is the drive's left limit, so the step leaving it
            // carries the whole step of the drive however short it is: the
            // limit asks the same fraction of every retry, and the restart
            // collapses to the floor before it can reach the completion. That
            // realization's width is the edge's, not one an error term chose
            // (`BreakpointManager::replace_edge_completions`), and the
            // other limits still judge the step crossing it.
            let activity_limit = if !first_accepted_transient_step
                && !lte_estimator.uses_accepted_solution_reference()
                && !breakpoints.crosses_edge_from(t)
            {
                Self::nonlinear_terminal_activity_limit(
                    &nonlinear_terminal_solution_indices,
                    &solution,
                    &new_solution,
                    dt,
                    self.config.transient_node_activity_bound,
                )
            } else {
                None
            };
            let non_charge_truncation_limit = Self::min_truncation_limit(
                Self::min_truncation_limit(ltra_truncation_limit, cpl_interpolation_limit),
                Self::min_truncation_limit(arriving_wave_limit, activity_limit),
            );
            // Filter output error is independent of charge LTE coverage.
            // Retain its limit for both retries and post-promotion growth.
            #[cfg(feature = "veriloga")]
            let non_charge_truncation_limit = if laplace_controls.is_empty() {
                non_charge_truncation_limit
            } else {
                let limit = laplace_controls
                    .iter()
                    .filter_map(|site| {
                        site.limit(
                            &circuit,
                            dt,
                            mosfet_history.accepted_dt_prev,
                            transient_lte_reltol,
                        )
                    })
                    .reduce(Value::min);
                Self::min_truncation_limit(non_charge_truncation_limit, limit)
            };
            let candidate_truncation_limit =
                Self::min_truncation_limit(device_truncation_limit, non_charge_truncation_limit);
            total_trunc_nanos += truncation_phase_start.elapsed().as_nanos();
            let middle_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);

            // Resolve model events and discontinuities at the converged candidate
            // before estimating its error against smooth accepted history. A
            // finite source jump cannot satisfy that estimate at any smaller dt.
            let candidate_model_discontinuity =
                reject_for_veriloga_event_refinement!(&new_solution, step_time, middle_phase_start);
            // Each candidate of the search solves the same step to another
            // end; none is a recovery, so none counts against the step's
            // retries.
            if splits_switch_thresholds
                && !locked_replay_hidden_attempt
                && switch_crossings.advance(
                    &circuit,
                    (t, &solution),
                    (step_time, &new_solution),
                    timestep.hard_min_dt().max(1.0e-9 * dt),
                ) == switch_crossing::SwitchCrossingStep::Retry
            {
                self.record_convergence(|quality| quality.record_timestep_reduction());
                trap_order = Self::trapezoidal_order_after_timestep_control_reject(step_trap_order);
                restore_rejected_transient_nonlinear_state!();
                total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                continue;
            }

            // Phase history must be accurate when its new interval is stored;
            // a later delayed query cannot repair an already accepted bracket.
            // Charge-LTE exemptions, fixed grids, startup, and retry-floor
            // recovery therefore cannot silently waive this physical-current
            // check. The acceptance barrier checks again after mixed settling.
            let phase_step_control = if locked_replay_hidden_attempt {
                // This replay-only Newton probe is unconditionally rejected
                // below; it is not proposing an interval for stored history.
                None
            } else {
                self.bjt_phase_step_control(
                    &circuit,
                    &bjt_history,
                    AcceptedReactiveStep {
                        accepted_solution: &new_solution,
                        accepted_time: step_time,
                        dt,
                        coeff: &coeff,
                        bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                    },
                    &vbic_snapshot_cache,
                    trial_phase_context,
                )?
            };
            if let Some(control) = phase_step_control
                && let Some(retry_dt) = control.retry_step(
                    dt,
                    timestep.hard_min_dt(),
                    locked_grid.is_some(),
                    retry_count >= MAX_RETRIES,
                    &circuit,
                )?
            {
                retry_count += 1;
                self.record_convergence(|quality| quality.record_timestep_reduction());
                trap_order = Self::trapezoidal_order_after_timestep_control_reject(step_trap_order);
                timestep.force_step(retry_dt);
                restore_rejected_transient_nonlinear_state!();
                total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                continue;
            }

            #[cfg(feature = "veriloga")]
            if !locked_replay_hidden_attempt
                && let Some(found) = carried_errors.find(&circuit, step_time)
            {
                trap_order = Self::trapezoidal_order_after_timestep_control_reject(step_trap_order);
                timestep.force_step(dt);
                restore_rejected_transient_nonlinear_state!();
                // The circuit takes the step again by the rule that leaves no
                // rate of the step before in it, and then the mean, as after
                // any alternation.
                next_trapezoid_step = TrapezoidStep::Gear;
                for name in carried_errors.switch(found, &mut circuit) {
                    self.tell_nested_ddt_on_gear(name, step_time);
                }
                total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                continue;
            }

            if !xyce_iteration_error_control
                && !candidate_model_discontinuity
                && locked_grid.is_none()
                && let Some(limit) = candidate_truncation_limit
                && Self::should_retry_ngspice_charge_truncation(limit, dt)
            {
                let retry_dt = limit.clamp(timestep.hard_min_dt(), max_step);
                let can_shrink = retry_dt < dt * 0.999;
                let retry_budget_available = retry_count < MAX_RETRIES;
                if !can_shrink || !retry_budget_available {
                    log::debug!(
                        "Candidate truncation reached minimum retry step at t={:.6e}, dt={:.3e}, limit={:.3e}, retry_count={}; accepting converged solution",
                        t,
                        dt,
                        limit,
                        retry_count
                    );
                } else {
                    // Routine LTE step-rejection diagnostics, not a user-facing
                    // condition: keep them at debug so healthy runs have a
                    // clean stderr at the default log level.
                    log::debug!(
                        "Candidate truncation reject at t={:.6e}, dt={:.3e}, limit={:.3e}, cap={:?}, ind={:?}, bjt={:?}, jfet={:?}, dio={:?}, mos={:?}, vdmos={:?}, ltra={:?}, method={:?}, order={}",
                        t,
                        dt,
                        limit,
                        capacitor_truncation_limit,
                        inductor_truncation_limit,
                        bjt_truncation_limit,
                        jfet_truncation_limit,
                        diode_truncation_limit,
                        mosfet_truncation_limit,
                        vdmos_truncation_limit,
                        ltra_truncation_limit,
                        current_method,
                        step_trap_order
                    );
                    retry_count += 1;
                    self.record_convergence(|quality| quality.record_lte_rejection());
                    // Match ngspice truncation retries: keep the current integration
                    // order and only reduce the timestep.
                    trap_order =
                        Self::trapezoidal_order_after_timestep_control_reject(step_trap_order);
                    timestep.force_step(retry_dt);
                    restore_rejected_transient_nonlinear_state!();
                    total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                    continue;
                }
            }

            // A truncation retry may land naturally at the requested time.
            // In that case the loop above kept its original interval. If
            // the step really does overrun, discard this linear trial and
            // refit it before changing any accepted history.
            if let Some(stop) = overrun {
                restore_rejected_transient_nonlinear_state!();
                checkpoint_stop::insert_stop(&mut breakpoints, stop, step_time)?;
                total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                continue;
            }

            // Check LTE for physics accuracy
            let defer_voltage_lte_to_bjt_truncation =
                Self::bjt_charge_truncation_covers_transient_lte(&circuit, bjt_truncation_limit);
            let defer_voltage_lte_to_jfet_truncation = !has_bjts
                && Self::jfet_charge_truncation_covers_transient_lte(
                    &circuit,
                    jfet_truncation_limit,
                );
            let defer_voltage_lte_to_mosfet_truncation = !has_bjts
                && circuit.jfets.is_empty()
                && Self::mosfet_charge_truncation_covers_transient_lte(
                    &circuit,
                    mosfet_truncation_limit,
                );
            let defer_voltage_lte_to_ngspice_device_truncation = !keep_voltage_estimator
                && Self::ngspice_device_truncation_covers_transient_lte(
                    &circuit,
                    capacitor_truncation_limit,
                    inductor_truncation_limit,
                    bjt_truncation_limit,
                    jfet_truncation_limit,
                    diode_truncation_limit,
                    mosfet_truncation_limit,
                    vdmos_truncation_limit,
                    veriloga_truncation_limit,
                );
            let legacy_xyce_breakpoint_restart_controls_lte = lte_estimator
                .uses_accepted_solution_reference()
                && xyce_lte_restart_first_step
                && !self.config.transient_new_bp_stepping;
            // The native arm restarts predictor history at every breakpoint
            // landing (the two `restart_history_from` calls at the accepted
            // step below), so the step that follows one carries a single point
            // of history and therefore a constant predictor;
            // `LteEstimator::predictor_is_constant` records why the number that
            // comes out of it bounds nothing. The acceptance criterion that
            // replaces it is ngspice's: `CKTterr` estimates charge and flux
            // states and never forms a voltage LTE at all, and on this arm
            // `uses_ngspice_charge_truncation` is true, so every device
            // family's ngspice truncation limit is computed and already
            // enforced above - a stateful node keeps its own bound at this
            // step, and a stateless one never had truncation error to bound.
            // The Xyce arm beside this line does the same at its own restart.
            let native_breakpoint_restart_controls_lte = !lte_estimator
                .uses_accepted_solution_reference()
                && !first_accepted_transient_step
                && lte_estimator.predictor_is_constant();
            // An ideal switch that changed state over this step stepped the
            // nodes it drives at the candidate. The voltage estimate measures
            // the candidate against a predictor through the accepted history,
            // so it reads that step as truncation error, and the step is as
            // large at any dt: retries end at the floor, where force-accepts
            // walk the nodes across it in bounded increments, one accepted
            // point each. The reactive elements' charge truncation still
            // bounds this step, as ngspice's does, which forms no voltage
            // estimate at all.
            let ideal_switch_stepped = circuit.ideal_switch_stepped_since_accepted();
            let device_or_startup_controls_lte = first_accepted_transient_step
                || candidate_model_discontinuity
                || ideal_switch_stepped
                || legacy_xyce_breakpoint_restart_controls_lte
                || native_breakpoint_restart_controls_lte
                || (!lte_estimator.uses_accepted_solution_reference()
                    && (defer_voltage_lte_to_bjt_truncation
                        || defer_voltage_lte_to_jfet_truncation
                        || defer_voltage_lte_to_mosfet_truncation
                        || defer_voltage_lte_to_ngspice_device_truncation));
            let (lte, lte_accept) = if device_or_startup_controls_lte {
                // For the first point after initialization/restart and decks covered by
                // ngspice device-local truncation (CAPtrunc, MOStrunc,
                // BJTtrunc, generated compact-model truncation, etc.), a
                // converged Newton solution at the imposed dt is the
                // acceptance criterion.
                (0.0, true)
            } else {
                Self::estimate_transient_lte(
                    &circuit,
                    &new_solution,
                    predicted.then_some(predicted_solution.as_slice()),
                    truncation_step,
                    is_strictly_linear_transient,
                    VoltageLteConfig {
                        estimator: &lte_estimator,
                        excluded_nodes: &voltage_lte_excluded_nodes,
                        xyce_excluded_indices: &xyce_lte_excluded_indices,
                    },
                )
            };
            // Xyce CONSTSTEP still evaluates LTE for integration-order
            // selection, but the estimate cannot reject or resize a
            // prescribed grid step.
            let iteration_control_accepts = xyce_iteration_step_accepts(
                nonlinear_iterations,
                self.config.transient_timeint_nlmax,
                self.config.transient_timesteps_reversal,
            );
            let accept = if locked_replay_hidden_attempt {
                false
            } else {
                locked_grid.is_some()
                    || if xyce_iteration_error_control {
                        iteration_control_accepts
                    } else {
                        lte_accept
                    }
            };
            let xyce_order_two_trial_eligible = lte_estimator.uses_accepted_solution_reference()
                && xyce_allows_order_two(xyce_max_order)
                && accept
                && !first_accepted_transient_step
                && !xyce_lte_restart_first_step
                && !candidate_model_discontinuity
                && !at_breakpoint
                && step_trap_order == 1
                && matches!(
                    current_method,
                    IntegrationMethod::Trapezoidal
                        | IntegrationMethod::TrapGear
                        | IntegrationMethod::Gear2
                );
            let xyce_promotes_order_two = xyce_order_two_trial_eligible
                && (xyce_iteration_error_control
                    || lte_estimator.xyce_should_promote_order_two(lte));
            let xyce_history_order = if xyce_promotes_order_two {
                2
            } else {
                step_trap_order
            };
            let xyce_accepted_ratio_order = if xyce_order_two_trial_eligible {
                2
            } else {
                step_trap_order
            };
            let xyce_rejected_order = xyce_lte_recovery_order(
                match current_method {
                    IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear => 1,
                    IntegrationMethod::Gear2 if retry_count > 0 || xyce_step_failure_count > 0 => 1,
                    _ => step_trap_order,
                },
                xyce_min_order,
            );
            let xyce_first_failure = xyce_step_failure_count == 0;
            let lte_scale = if xyce_iteration_error_control {
                xyce_iteration_step_scale(
                    nonlinear_iterations,
                    self.config.transient_timeint_nlmin,
                    self.config.transient_timeint_nlmax,
                )
            } else if first_accepted_transient_step
                || (is_strictly_linear_transient
                    && !lte_estimator.uses_accepted_solution_reference())
            {
                1.0
            } else if lte_estimator.uses_accepted_solution_reference() {
                if accept {
                    lte_estimator.xyce_accepted_step_scale(
                        lte,
                        current_method,
                        xyce_accepted_ratio_order,
                    )
                } else {
                    lte_estimator.xyce_rejected_step_scale(
                        lte,
                        current_method,
                        xyce_rejected_order,
                        xyce_first_failure,
                    )
                }
            } else {
                lte_estimator.recommend_scale(lte)
            };
            if !accept {
                retry_count += 1;
                if lte_estimator.uses_accepted_solution_reference() {
                    xyce_step_failure_count = xyce_step_failure_count.saturating_add(1);
                }
                // A locked replay's hidden attempt and an ERROPTION=1
                // iteration-count reject are not truncation-error rejects.
                let lte_rejected =
                    !lte_accept && !locked_replay_hidden_attempt && !xyce_iteration_error_control;
                self.record_convergence(|quality| {
                    if lte_rejected {
                        quality.record_lte_rejection();
                    } else {
                        quality.record_timestep_reduction();
                    }
                });
                let recovery_order = if lte_estimator.uses_accepted_solution_reference() {
                    xyce_rejected_order
                } else {
                    Self::trapezoidal_order_after_timestep_control_reject(step_trap_order)
                };
                // ERROPTION=1 rejection is only a /8 retry: unlike LTE
                // recovery it neither rolls back history nor demotes order.
                trap_order = xyce_rejected_attempt_order(
                    xyce_iteration_error_control,
                    step_trap_order,
                    recovery_order,
                );
                if xyce_iteration_error_control {
                    // Xyce OneStep.C applies the exact /8 reversal retry and
                    // clamps only to the controller's machine floor and caps.
                    timestep.force_step(xyce_iteration_retry_timestep(
                        dt,
                        timestep.hard_min_dt(),
                        max_step,
                    ));
                } else if lte_estimator.uses_accepted_solution_reference() {
                    // Xyce-mode LTE is normalized against its own TIMEINT
                    // tolerance, whereas the legacy timestep controller has a
                    // fixed 1e-3 target. Apply the estimator's order-aware
                    // scale directly so a rejected Xyce step always shrinks.
                    timestep.force_step((dt * lte_scale).clamp(timestep.hard_min_dt(), max_step));
                } else {
                    timestep.adjust(lte / lte_scale);
                }
                if !xyce_iteration_error_control {
                    let clamped_retry_dt = Self::apply_retry_timestep_floor(
                        timestep.dt(),
                        legacy_bjt_retry_floor_dt,
                        dt,
                        max_step,
                    );
                    if clamped_retry_dt > timestep.dt() + 1e-30 {
                        timestep.force_step(clamped_retry_dt);
                    }
                }

                // Force accept when recovery is unlikely:
                // - After MAX_RETRIES attempts (regardless of timestep state), OR
                // - At minimum timestep AND at least MIN_RETRIES_AT_MIN have been tried
                // This prevents both infinite loops and force-accept floods
                let at_min_dt = if xyce_iteration_error_control {
                    timestep.is_at_minimum()
                } else {
                    Self::is_at_effective_retry_minimum(&timestep, legacy_bjt_retry_floor_dt)
                };
                let exhausted_retries = retry_count >= MAX_RETRIES;
                let exhausted_at_min = at_min_dt && retry_count >= MIN_RETRIES_AT_MINIMUM_TIMESTEP;
                let mut force_accepted_rejected_lte_step = false;

                if exhausted_retries || exhausted_at_min {
                    if lte_estimator.uses_accepted_solution_reference() {
                        log::error!(
                            "Xyce transient LTE recovery exhausted at t={:.12e}s (dt={:.3e}, retries={})",
                            step_time,
                            dt,
                            retry_count
                        );
                        restore_rejected_transient_nonlinear_state!();
                        return Err(SimulationError::ConvergenceFailed(total_step_attempts));
                    }
                    let bounded_force_candidate = Self::bounded_force_accept_candidate(
                        &circuit,
                        &solution,
                        &new_solution,
                        step_time,
                        trial_source_side,
                        ForceAcceptLimits {
                            num_nodes,
                            force_accept_delta_limit,
                            protected_nodes: &force_accept_protected_nodes,
                            ideal_output_pairs: &ideal_output_pairs,
                        },
                    )?;
                    let expected_source_delta = Self::max_expected_source_delta(
                        &circuit,
                        step_started_at,
                        source_activity_end,
                    );
                    let unbounded_force_candidate = Self::is_unbounded_step(
                        &solution,
                        &bounded_force_candidate,
                        expected_source_delta,
                        num_nodes,
                        &force_accept_protected_nodes,
                    );
                    let use_static_source_recovery_guards = !circuit.has_event_driven_boundaries()
                        && voltage_lte_excluded_nodes.is_empty();
                    let excessive_quiet_force_candidate = use_static_source_recovery_guards
                        && Self::is_excessive_quiet_force_candidate(
                            &solution,
                            &bounded_force_candidate,
                            expected_source_delta,
                            num_nodes,
                            force_accept_delta_limit,
                        );
                    let stagnant_force_candidate = use_static_source_recovery_guards
                        && Self::is_stagnant_force_candidate(
                            &circuit,
                            &solution,
                            &bounded_force_candidate,
                            num_nodes,
                            self.voltage_abstol(),
                            self.current_abstol(),
                        );

                    if enforce_force_candidate_safety
                        && (unbounded_force_candidate
                            || excessive_quiet_force_candidate
                            || !had_solver_candidate
                            || stagnant_force_candidate)
                    {
                        stale_accept_count += 1;
                        let boosted = if stagnant_force_candidate || excessive_quiet_force_candidate
                        {
                            Self::force_accept_recovery_timestep(
                                dt,
                                timestep.preferred_min_dt(),
                                max_step,
                                None,
                            )
                        } else {
                            (dt * 4.0).min(max_step)
                        };
                        if boosted > dt {
                            timestep.force_step(boosted);
                        }
                        if stale_accept_count >= 8 {
                            if unbounded_force_candidate {
                                log::error!(
                                    "Transient diverged at t={:.6e}s: repeated unbounded LTE force-accept candidates",
                                    t
                                );
                            } else if excessive_quiet_force_candidate {
                                log::error!(
                                    "Transient stalled near t={:.6e}s: quiet-source LTE force-accept candidates exceeded the bounded step envelope",
                                    t
                                );
                            } else if stagnant_force_candidate {
                                log::error!(
                                    "Transient stalled near t={:.6e}s: stagnant LTE force-accept candidates made no progress",
                                    t
                                );
                            }
                            return Err(SimulationError::ConvergenceFailed(total_step_attempts));
                        }
                        restore_rejected_transient_nonlinear_state!();
                        continue;
                    }
                    let clipped_force_candidate = Self::is_clipped_force_candidate(
                        &solution,
                        &new_solution,
                        num_nodes,
                        force_accept_delta_limit,
                    );
                    new_solution = bounded_force_candidate;

                    if circuit.has_nonlinear_devices() {
                        self.update_transient_nonlinear_devices(
                            &mut circuit,
                            matrix.team(),
                            &new_solution,
                        )?;
                    }
                    reject_for_veriloga_event_refinement!(
                        &new_solution,
                        step_time,
                        middle_phase_start
                    );
                    finalize_model_finish_candidate!();
                    if clipped_force_candidate {
                        if fixed_method.is_none() {
                            trapgear.force_method(IntegrationMethod::Gear2);
                        }
                        timestep.force_step((dt * 0.5).min(max_step));
                    }
                    stale_accept_count = 0;
                    force_accepted_rejected_lte_step = true;

                    let accepted_from = t;
                    t = step_time;
                    let scheduled_breakpoint = breakpoints.at_breakpoint(t);
                    let mut hit_breakpoint = accepted_step_hits_breakpoint(
                        landed_device_event,
                        at_breakpoint,
                        scheduled_breakpoint,
                    );
                    // A step cut to an exact discrete landing keeps its own
                    // time; see the accepted step's snap below.
                    if hit_breakpoint
                        && scheduled_breakpoint
                        && !landed_device_event
                        && !landing_only
                        && !has_exact_transient_history
                        && !analysis_final_step
                    {
                        let snapped = breakpoints.snap_to_breakpoint(t);
                        // The endpoint needs its own final-step solve.
                        if snapped != tstop {
                            t = snapped;
                        }
                    }
                    if hit_breakpoint
                        && !landed_device_event
                        && breakpoints.lands_without_restart(t)
                    {
                        // Nothing restarts at a landing only, as at the
                        // accepted step's below. The step it cut failed its
                        // error test, so it is not the one to resume.
                        hit_breakpoint = false;
                        if let Some(step) = veriloga_refinement_approach_step {
                            breakpoints.restore_approach_step(step);
                        }
                        let leaving = breakpoints.mark_landing_solved(t);
                        leave_sample(&mut timestep, leaving, veriloga_refinement_approach_step);
                    }
                    if hit_breakpoint {
                        let edge_completion_resume = breakpoints.edge_completion_resume(t);
                        let approach = veriloga_refinement_approach_step;
                        if let Some(step) = approach {
                            breakpoints.restore_approach_step(step);
                        }
                        let restart_dt = if landed_device_event {
                            breakpoints.mark_external_breakpoint_solved(
                                t,
                                approach.map_or(dt, |step| step.max(dt)),
                            )
                        } else {
                            breakpoints.mark_breakpoint_solved(t)
                        };
                        let restart_dt = if physical_event {
                            approach.unwrap_or(dt)
                        } else {
                            restart_dt
                        };
                        let controller_dt = approach
                            .into_iter()
                            .chain(edge_completion_resume)
                            .reduce(Value::max)
                            .map_or(timestep.dt(), |step| step.max(timestep.dt()));
                        timestep.force_step(restart_dt.min(controller_dt).min(max_step));
                    }
                    if numerical.timestep != TimestepPolicy::Xyce {
                        raise_floor_to_accepted_clock(
                            policy_min_dt.max(model_min_dt),
                            t,
                            &mut timestep,
                            &mut circuit,
                            &mut breakpoints,
                        );
                    }
                    if !landed_device_event {
                        // A step that is not one of the chase's own landings
                        // ends it, whether or not it hit a breakpoint.
                        veriloga_refinement_approach_step = None;
                        stagnant_root_landings = 0;
                    }

                    bjt::arrival::validate_clock(has_exact_transient_history, step_time, t)?;
                    let method_after_step = current_integration_method(&trapgear);
                    let force_accept_bjt_truncation_limit = if has_bjts {
                        Self::bjt_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            step_time,
                            truncation_step,
                            &bjt_history,
                            &vbic_snapshot_cache,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                            trial_phase_context,
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_jfet_truncation_limit = if !circuit.jfets.is_empty() {
                        Self::jfet_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &jfet_history,
                            suppress_gate_charge,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_capacitor_truncation_limit = if !circuit.capacitors.is_empty()
                    {
                        Self::capacitor_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            None,
                            truncation_step,
                            (
                                mosfet_history.accepted_dt_prev,
                                mosfet_history.accepted_dt_prev_prev,
                            ),
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                            None,
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_inductor_truncation_limit = if !circuit.inductors.is_empty() {
                        Self::inductor_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            None,
                            truncation_step,
                            (
                                mosfet_history.accepted_dt_prev,
                                mosfet_history.accepted_dt_prev_prev,
                            ),
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_diode_truncation_limit = if !circuit.diodes.is_empty() {
                        Self::diode_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &diode_history,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_mosfet_truncation_limit =
                        if !suppress_gate_charge && !circuit.mosfets.is_empty() {
                            Self::mosfet_ngspice_truncation_limit(
                                &circuit,
                                &new_solution,
                                truncation_step,
                                &mosfet_history,
                                NgspiceTruncationTolerances {
                                    reltol: transient_lte_reltol,
                                    current_abstol: self.current_abstol(),
                                    charge_abstol: self.charge_abstol(),
                                    trtol: self.transient_trtol(),
                                },
                                None,
                            )
                            .filter(|limit| limit.is_finite() && *limit > 0.0)
                        } else {
                            None
                        };
                    let force_accept_vdmos_truncation_limit = if !circuit.vdmoses.is_empty() {
                        Self::vdmos_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &vdmos_history,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_b3soi_truncation_limit = if circuit.has_b3soi_devices() {
                        Self::b3soi_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &b3soi_history,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_bsim3_truncation_limit = if circuit.has_bsim3v3_devices() {
                        Self::bsim3_ngspice_truncation_limit(
                            &circuit,
                            &new_solution,
                            truncation_step,
                            &bsim3_history,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    let force_accept_bsim4_truncation_limit = if circuit.has_bsim4v8_devices() {
                        Self::bsim4_ngspice_truncation_limit(
                            &circuit,
                            bsim4_load.as_mut(),
                            &new_solution,
                            truncation_step,
                            &bsim4_history,
                            NgspiceTruncationTolerances {
                                reltol: transient_lte_reltol,
                                current_abstol: self.current_abstol(),
                                charge_abstol: self.charge_abstol(),
                                trtol: self.transient_trtol(),
                            },
                        )
                        .filter(|limit| limit.is_finite() && *limit > 0.0)
                    } else {
                        None
                    };
                    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
                    let force_accept_veriloga_truncation_limit =
                        if circuit.has_any_veriloga_devices() {
                            Self::veriloga_ngspice_truncation_limit(
                                &circuit,
                                &new_solution,
                                #[cfg(feature = "veriloga")]
                                truncation::RuntimeChargeWalk::default(),
                                truncation_step,
                                mosfet_history.accepted_dt_prev,
                                mosfet_history.accepted_dt_prev_prev,
                                NgspiceTruncationTolerances {
                                    reltol: transient_lte_reltol,
                                    current_abstol: self.current_abstol(),
                                    charge_abstol: self.charge_abstol(),
                                    trtol: self.transient_trtol(),
                                },
                            )
                        } else {
                            None
                        };
                    #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
                    let force_accept_veriloga_truncation_limit: Option<Value> = None;
                    let force_accept_device_truncation_limit = Self::min_truncation_limit(
                        Self::min_truncation_limit(
                            Self::min_truncation_limit(
                                Self::min_truncation_limit(
                                    Self::min_truncation_limit(
                                        Self::min_truncation_limit(
                                            Self::min_truncation_limit(
                                                Self::min_truncation_limit(
                                                    force_accept_capacitor_truncation_limit,
                                                    force_accept_inductor_truncation_limit,
                                                ),
                                                force_accept_bjt_truncation_limit,
                                            ),
                                            force_accept_jfet_truncation_limit,
                                        ),
                                        force_accept_diode_truncation_limit,
                                    ),
                                    force_accept_mosfet_truncation_limit,
                                ),
                                force_accept_vdmos_truncation_limit,
                            ),
                            force_accept_b3soi_truncation_limit,
                        ),
                        Self::min_truncation_limit(
                            Self::min_truncation_limit(
                                force_accept_bsim3_truncation_limit,
                                force_accept_bsim4_truncation_limit,
                            ),
                            force_accept_veriloga_truncation_limit,
                        ),
                    );
                    let capture_xyce_static_history = size > 0
                        && numerical.timestep == TimestepPolicy::Xyce
                        && !uses_direct_xyce_dae
                        && (xyce_static_history.is_some()
                            || xyce_one_step_order2
                            || xyce_promotes_order_two);
                    let mut xyce_static_history_candidate = None;
                    if uses_direct_xyce_dae {
                        capture_direct_xyce_histories(
                            &circuit,
                            &new_solution,
                            t,
                            xyce_direct_vectors
                                .as_mut()
                                .expect("direct Xyce DAE vectors are allocated for the gated path"),
                            xyce_direct_q_candidate
                                .as_mut()
                                .expect("direct Xyce Q scratch is allocated for the gated path"),
                            xyce_direct_static_candidate.as_mut().expect(
                                "direct Xyce static scratch is allocated for the gated path",
                            ),
                        )
                        .map_err(SimulationError::Circuit)?;
                    }
                    let acceptance_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                    let has_external_models =
                        circuit.has_xspice_devices() || circuit.has_any_veriloga_devices();
                    let outgoing_event = if physical_event {
                        Some(self.prepare_physical_event(
                            &circuit, &bjt_history,
                            state_commit::physical_event::PhysicalEventStep {
                                diode_history: &diode_history,
                                integration_coefficients: Some(&coeff),
                                incoming: &new_solution, time: t, dt,
                                phase_events: state_commit::physical_event::PhysicalEventOrders::FromCauses {
                                    sources: physical_sources.as_ref().expect("physical source owner"),
                                    accepted_time: step_started_at,
                                    landing_from: physical_landing.map_or(t, |landing| landing.from),
                                    longest_step: max_step,
                                },
                            },
                            &physical_options, physical_flux_tolerance, abort,
                        )?)
                    } else {
                        None
                    };
                    // The step that ends at an event publishes its own
                    // solution, the left limit; the integration leaves the
                    // event from the outgoing state.
                    let mut left_limit = if outgoing_event.is_some() {
                        Some(self.accept_left_limit_copy(
                            left_limit::LeftLimitStep {
                                circuit: &circuit,
                                matrix: &mut matrix,
                                incoming: &new_solution,
                                time: t,
                                dt,
                                coefficients: &coeff,
                                xyce_one_step_order2,
                                baseline_diag_gmin: transient_baseline_diag_gmin,
                                initial_step: analysis_initial_step,
                                final_step: analysis_final_step,
                                retained_transport_bytes: retained_scheduled_transport_bytes,
                                histories: TransientDeviceHistories {
                                    bjt: &mut bjt_history,
                                    jfet: &mut jfet_history,
                                    diode: &mut diode_history,
                                    mosfet: &mut mosfet_history,
                                    vdmos: &mut vdmos_history,
                                    b3soi: &mut b3soi_history,
                                    bsim3: &mut bsim3_history,
                                    bsim4: &mut bsim4_history,
                                },
                                bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                                snapshots: AcceptedReactiveSnapshots {
                                    physical_event: None,
                                    left_limit_observation: true,
                                    bjt_phase: trial_phase_context,
                                    xyce_one_step_order2,
                                    vbic_snapshots: Some(vbic_snapshot_cache.as_slice()),
                                    capacitor_accepted_states: None,
                                    mosfet_caps: None,
                                    bsim4_charges: None,
                                    network_load: None,
                                    suppress_gate_charge_history: suppress_gate_charge,
                                    tline_dc_refs: &tline_dc_refs,
                                    coupled_tline_refs: &coupled_tline_refs,
                                },
                                breakpoints: &breakpoints,
                                tstop,
                                pending_dynamic_breakpoints: &pending_dynamic_tline_breakpoints,
                            },
                            abort,
                        )?)
                    } else {
                        None
                    };
                    if let Some(event) = &outgoing_event {
                        new_solution.clone_from(&event.state().solution);
                    }
                    let impulse_observation = outgoing_event
                        .as_ref()
                        .map(|event| {
                            let pending_sample_values = capture_plan
                                .analog_values_per_sample()
                                .saturating_add(result.store_traces.len())
                                .saturating_add(result.device_op_traces.len())
                                .saturating_add(1);
                            physical_impulse_plan
                                .as_ref()
                                .ok_or_else(|| {
                                    SimulationError::Circuit(
                                        "physical current observation plan is missing".into(),
                                    )
                                })?
                                .prepare(
                                    &mut result,
                                    rows.time(),
                                    event,
                                    retained_result_values
                                        .saturating_add(retained_scheduled_checkpoint_values)
                                        .saturating_add(pending_sample_values),
                                    &self.config.resource_limits,
                                    abort,
                                )
                        })
                        .transpose()?;
                    let accepted_phase_context = outgoing_event
                        .as_ref()
                        .map_or(trial_phase_context, |event| event.phase_context());
                    // A source corner here reaches an `absdelay` output one
                    // delay later; the delay lands a point on it.
                    if veriloga_source_corners.is_some() {
                        circuit.set_veriloga_source_corner(t, at_source_corner(t))?;
                    }
                    let (model_discontinuity, static_history) = self.accept_transient_models(
                        abort,
                        &mut circuit,
                        &mut matrix,
                        &mut new_solution,
                        t,
                        dt,
                        &coeff,
                        xyce_one_step_order2,
                        capture_xyce_static_history,
                        transient_baseline_diag_gmin,
                        analysis_initial_step,
                        analysis_final_step,
                        Some(acceptance::NativeHistoryAcceptance {
                            retained_transport_bytes: retained_scheduled_transport_bytes,
                            histories: TransientDeviceHistories {
                                bjt: &mut bjt_history,
                                jfet: &mut jfet_history,
                                diode: &mut diode_history,
                                mosfet: &mut mosfet_history,
                                vdmos: &mut vdmos_history,
                                b3soi: &mut b3soi_history,
                                bsim3: &mut bsim3_history,
                                bsim4: &mut bsim4_history,
                            },
                            bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                            snapshots: AcceptedReactiveSnapshots {
                                physical_event: outgoing_event.as_ref(),
                                left_limit_observation: false,
                                bjt_phase: accepted_phase_context,
                                xyce_one_step_order2,
                                vbic_snapshots: Some(vbic_snapshot_cache.as_slice()),
                                capacitor_accepted_states: None,
                                mosfet_caps: None,
                                bsim4_charges: None,
                                network_load: None,
                                suppress_gate_charge_history: suppress_gate_charge,
                                tline_dc_refs: &tline_dc_refs,
                                coupled_tline_refs: &coupled_tline_refs,
                            },
                            scheduling: ReactiveBreakpointScheduling {
                                breakpoints: &mut breakpoints,
                                tstop,
                                voltage_reltol: self.voltage_reltol(),
                                current_abstol: self.current_abstol(),
                            },
                            sink: DynamicBreakpointSink {
                                pending_dynamic_breakpoints: &mut pending_dynamic_tline_breakpoints,
                            },
                        }),
                    )?;
                    next_trapezoid_step = trapezoid_step.after(circuit.module_charge_rings());
                    #[cfg(feature = "veriloga")]
                    carried_errors.accept(&mut circuit, step_time, dt);
                    if let Some(observation) = impulse_observation {
                        retained_result_values =
                            retained_result_values.saturating_add(observation.commit());
                    }
                    total_acceptance_nanos += acceptance_phase_start.elapsed().as_nanos();
                    if let Some(history) = static_history {
                        xyce_static_history_candidate = Some(history);
                    }
                    if has_external_models {
                        Self::collect_xspice_runtime_breakpoints(
                            &mut circuit,
                            &mut breakpoints,
                            t,
                            (tstop, max_step),
                            true,
                        )?;
                    }
                    // A sampled-and-held input's new sample restarts the
                    // integration order and nothing else: the step after it
                    // stays the controller's (`ModelDiscontinuity::SampledHold`).
                    let model_restart_dt = (model_discontinuity
                        == crate::circuit::ModelDiscontinuity::Step
                        && !hit_breakpoint)
                        .then(|| {
                            // Same rule as the breakpoint restarts below: a
                            // discontinuity announced on a step an event had
                            // already cut restarts from the step it interrupted,
                            // not from the width of that cut.
                            let interrupted =
                                veriloga_refinement_approach_step.map_or(dt, |step| step.max(dt));
                            breakpoints.mark_external_breakpoint_solved(t, interrupted)
                        });
                    hit_breakpoint |= model_discontinuity.restarts_integration();
                    (
                        pending_veriloga_event_time,
                        pending_analog_model_event,
                        pending_landing_serves_activation,
                    ) = accepted_veriloga_event_time(
                        &mut circuit,
                        &mut veriloga_floor_grid,
                        (t, false),
                        timestep.hard_min_dt(),
                        (tstop, max_step),
                        breakpoints.next_after(t),
                    )?;
                    if analysis_final_step {
                        Self::publish_pending_model_finish(abort, pending_model_finish.take())?;
                    }
                    if Self::deliver_accepted_analog_tasks(
                        &mut circuit,
                        abort,
                        crate::ModelFinishPoint::Transient { time: t },
                    )? {
                        tstop = t;
                    }

                    // XSPICE voltage outputs are now projected and every external
                    // model has accepted the candidate. Commit controller histories
                    // afterward so their latest vector is the circuit
                    // solution that is checkpointed and starts the next step.
                    if fixed_method.is_none() {
                        if hit_breakpoint {
                            trapgear.restart_from(&new_solution);
                        } else {
                            trapgear.update(&new_solution, dt);
                        }
                    }
                    lte_estimator.record(&new_solution, dt);
                    let noise_sample_stepped = circuit
                        .transient_device_noise()
                        .is_some_and(|plan| plan.held_sample_steps(accepted_from, t));
                    if hit_breakpoint {
                        // `trapgear.restart_from` just above forgot the
                        // interval this breakpoint ended; the predictor has to
                        // forget it too, and until now only the Xyce arm did.
                        // Predictor-local history is the last three accepted
                        // points, all on the far side of the discontinuity the
                        // breakpoint exists to announce, and extrapolating them
                        // through it predicts a solution the step never had —
                        // a D/A edge continuing to fall, a ramp continuing past
                        // its corner. The estimator reads that as truncation
                        // error, and because the prediction is an extrapolation
                        // the error shrinks in proportion to the candidate
                        // width instead of with its cube, so halving the step
                        // halves the estimate and the controller keeps halving.
                        // The ladder ends only where `|curr - pred|` reaches
                        // abstol, tens of decades below any width the physics
                        // asks for. One accepted point of history predicts the
                        // constant it just accepted, which is exactly what the
                        // first step after a restart is entitled to assume.
                        lte_estimator.restart_history_from(&new_solution);
                        xyce_lte_restart_first_step =
                            lte_estimator.uses_accepted_solution_reference();
                    } else if (ideal_switch_stepped || noise_sample_stepped)
                        && !lte_estimator.uses_accepted_solution_reference()
                    {
                        // An ideal switch's change of state steps the solution
                        // too, and so does a new held noise sample: see the
                        // ordinary acceptance's restart.
                        lte_estimator.restart_history_from(&new_solution);
                    }
                    // The step after a forced one restarts at order one.
                    let next_step_trap_order =
                        if native_predictor_local && run_method == IntegrationMethod::Gear2 {
                            if physical_sources.is_some() {
                                step_trap_order
                            } else {
                                2
                            }
                        } else {
                            1
                        };
                    lte_estimator.set_method_order(effective_method_order(
                        method_after_step,
                        next_step_trap_order,
                    ));

                    solution.clone_from(&new_solution);
                    // A force-accepted point is an accepted point: the next
                    // step's injected densities follow its bias exactly as
                    // they follow an ordinary acceptance's.
                    if let Some(runtime) = transient_noise.as_mut() {
                        runtime.refresh_and_schedule(
                            &mut circuit,
                            &solution,
                            t,
                            abort,
                            &mut breakpoints,
                            tstop,
                        )?;
                    }
                    if let Some(history) = xyce_static_history_candidate {
                        xyce_static_history = Some(history);
                    }
                    if uses_direct_xyce_dae {
                        xyce_direct_accepted_q
                            .as_mut()
                            .expect("direct Xyce Q history is allocated for the gated path")
                            .copy_from_slice(
                                xyce_direct_q_candidate.as_deref().expect(
                                    "direct Xyce Q scratch is allocated for the gated path",
                                ),
                            );
                        xyce_direct_static_history
                            .get_or_insert_with(|| vec![0.0; size])
                            .copy_from_slice(xyce_direct_static_candidate.as_deref().expect(
                                "direct Xyce static scratch is allocated for the gated path",
                            ));
                    }
                    retry_count = 0;
                    event_refinement_retries = 0;
                    nonfinite_trial_failure = None;
                    xyce_step_failure_count = 0;
                    accepted_interval_count =
                        accepted_interval_count.checked_add(1).ok_or_else(|| {
                            SimulationError::Circuit(
                                "transient accepted-interval count overflowed".to_string(),
                            )
                        })?;
                    if !current_limits.is_empty() {
                        current_limits::accept(
                            &mut current_limits,
                            current_limits::LimitPoint {
                                matrix: &mut matrix,
                                physical: left_limit.is_some(),
                                time: t,
                                side: trial_source_side,
                                options: &physical_options,
                                flux_tolerance: physical_flux_tolerance,
                            },
                            &mut circuit,
                            &solution,
                            &derived_branch_currents,
                            &diode_history,
                            abort,
                        )?;
                    }
                    let (row_circuit, row_solution, row_sources) = match left_limit.as_mut() {
                        Some(row) => (
                            &mut *row.circuit,
                            row.solution.as_slice(),
                            TransientSampleSources {
                                source_side: trial_source_side,
                                mosfet_history: &row.mosfet,
                                jfet_history: &row.jfet,
                                bjt_history: &row.bjt,
                                diode_history: &row.diode,
                                charges: ChargeHistories {
                                    vdmos: &row.vdmos,
                                    b3soi: &row.b3soi,
                                    bsim3: &row.bsim3,
                                    bsim4: &row.bsim4,
                                },
                            },
                        ),
                        None => (
                            &mut circuit,
                            solution.as_slice(),
                            TransientSampleSources {
                                source_side: trial_source_side,
                                mosfet_history: &mosfet_history,
                                jfet_history: &jfet_history,
                                bjt_history: &bjt_history,
                                diode_history: &diode_history,
                                charges: ChargeHistories {
                                    vdmos: &vdmos_history,
                                    b3soi: &b3soi_history,
                                    bsim3: &bsim3_history,
                                    bsim4: &bsim4_history,
                                },
                            },
                        ),
                    };
                    let output_start = DiagnosticTimer::start(diagnostic_timing_enabled);
                    record_accepted_row!(row_circuit, row_solution, t, dt, row_sources);
                    total_output_nanos += output_start.elapsed().as_nanos();
                    if let Some(meter) = energy.as_mut() {
                        meter.accept(
                            t,
                            row_circuit,
                            row_solution,
                            row_sources,
                            effective_companion_method,
                        )?;
                    }
                    if left_limit.is_some() {
                        // The copy closed its step; the restart state closes it too.
                        circuit.accept_generic_switch_transient_step();
                        // The next step leaves from the restart state, not from the row.
                        if let Some(meter) = energy.as_mut() {
                            meter.leave_from(
                                t,
                                &mut circuit,
                                &solution,
                                TransientSampleSources {
                                    source_side: SourceTimeSide::RightLimit,
                                    mosfet_history: &mosfet_history,
                                    jfet_history: &jfet_history,
                                    bjt_history: &bjt_history,
                                    diode_history: &diode_history,
                                    charges: ChargeHistories {
                                        vdmos: &vdmos_history,
                                        b3soi: &b3soi_history,
                                        bsim3: &bsim3_history,
                                        bsim4: &bsim4_history,
                                    },
                                },
                            )?;
                        }
                    }
                    published_row_is_not_restart_state = left_limit.is_some();
                    matrix.close_newton_solve();
                    commit_accepted_row!(&mut circuit, t);
                    // A capture that stops the run ends it once the next step
                    // is proposed and checkpointed, as ngspice pauses after a
                    // point's output and before its next delta is cut
                    // (dctran.c): a checkpoint taken here then holds the step
                    // the run goes on with.
                    let stops_at_capture = match state_capture {
                        Some(capture) => capture.offer(
                            t,
                            &circuit,
                            &solution,
                            &matrix,
                            (
                                Some(state_capture::AcceptedStep {
                                    step: t - accepted_from,
                                    coefficients: coeff,
                                    follows: switch_crossings
                                        .follows(accepted_from, t)
                                        .max(cut_short(locked_cut_end, t)),
                                    dated_by: switch_crossings.dated_by(accepted_from),
                                    dated_logic: switch_crossings.dated_logic(accepted_from),
                                    restart: step_restarts,
                                }),
                                breakpoints.merge_tolerance(),
                            ),
                        )?,
                        None => false,
                    };
                    let next_force_dt = Self::force_accept_recovery_timestep(
                        dt,
                        timestep.preferred_min_dt(),
                        max_step,
                        force_accept_device_truncation_limit,
                    );
                    self.record_convergence(|quality| {
                        if quality.force_accepted_points == 0 {
                            log::warn!(
                                "transient point at t={t:e} accepted after exhausting LTE recovery; Newton converged, but waveform accuracy is not guaranteed at force-accepted points"
                            );
                        }
                        quality.record_force_accept(rows.points().saturating_sub(1))
                    });
                    // A force-accepted point arms the recovery budget; it does
                    // not spend it. Consecutive force-accepts re-arm it here,
                    // so the caps stay on for the whole burst and the two
                    // accepted points that follow it.
                    force_accept_cooldown = FORCE_ACCEPT_COOLDOWN_RETRIES;
                    timestep
                        .force_step(next_force_dt.min(model_restart_dt.unwrap_or(Value::INFINITY)));
                    restart_pending = true;
                    if matches!(
                        run_method,
                        IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
                    ) {
                        trap_order = 1;
                    } else if physical_sources.is_some()
                        && native_predictor_local
                        && current_method == IntegrationMethod::Gear2
                    {
                        trap_order = 2;
                    }
                    analysis_first_step_pending = false;
                    if xyce_lte_restart_first_step && !hit_breakpoint {
                        xyce_lte_restart_first_step = false;
                    }
                    accepted_point_guards!(
                        dt,
                        accepted_point_schedule(
                            &circuit,
                            step_started_at,
                            t,
                            timestep.hard_min_dt(),
                            livelock_dt_ceiling,
                        )
                    );
                    debug_assert_eq!(retry_count, 0);
                    debug_assert_eq!(xyce_step_failure_count, 0);
                    debug_assert_eq!(stale_accept_count, 0);
                    debug_assert!(!circuit.xyce_core_trial_invalid());
                    let scheduled_checkpoint_times = schedule_at(stops_at_capture);
                    let checkpoint_due = Self::scheduled_checkpoint_is_due(
                        scheduled_checkpoint_times,
                        scheduled_checkpoint_cursor,
                        t,
                    );
                    // A run restored here has no factors to go on with.
                    if checkpoint_due && let Some(load) = &mut network_load {
                        load.forget_factors();
                    }
                    if checkpoint_due && let Some(load) = &bsim4_load {
                        load.record_linearizations(&circuit, &mut bsim4_history);
                    }
                    let runtime_resume_blockers = if checkpoint_due {
                        Self::exact_integration_runtime_resume_blockers(
                            &circuit,
                            accepted_interval_count,
                        )
                    } else {
                        Vec::new()
                    };
                    let damped_status_checkpoint = if checkpoint_due {
                        xyce_damped_status
                            .as_ref()
                            .map(|status| status.capture_accepted_boundary_checkpoint())
                            .transpose()
                            .map_err(SimulationError::Circuit)?
                    } else {
                        None
                    };
                    if fft_recorder.is_some() {
                        fft_history = fft::HistoryRecorder::accepted(
                            &mut fft_recorder,
                            &rows,
                            &result,
                            netlist,
                            checkpoint_due || stops_at_capture || t >= requested_stop,
                            abort,
                        )?;
                    }
                    self.capture_scheduled_checkpoint_if_due(
                        ScheduledCheckpointPoint {
                            scheduled_times: scheduled_checkpoint_times,
                            cursor: &mut scheduled_checkpoint_cursor,
                            checkpoint_netlist,
                            accepted_time: t,
                            design_finished: abort
                                .model_control()
                                .is_some_and(|control| control.is_finished()),
                        },
                        ScheduledCheckpointIdentity {
                            fingerprint,
                            netlist_identity: &netlist_identity,
                            restart_identity: &restart_identity,
                            simulation_identity: &simulation_identity,
                        },
                        ScheduledCheckpointState {
                            fft_history: fft_history.as_ref(),
                            solution: &solution,
                            published: published_row_is_not_restart_state
                                .then(|| rows.published(&result)),
                            circuit: &circuit,
                            matrix: &matrix,
                            startup_mode,
                        },
                        ScheduledCheckpointIntegration {
                            integration_max_step: max_step,
                            integration_continuation: Some(ProposedIntegrationContinuation {
                                next_step: timestep.dt(),
                                breakpoint_span_ceiling: xyce_breakpoint_span_ceiling.ceiling(),
                                controller_max_step: timestep.max_dt(),
                                analysis_first_step_pending,
                                xyce_breakpoint_restart_pending: xyce_lte_restart_first_step,
                            }),
                            integration_stop_time: tstop,
                            pending_tline_arrivals: &pending_dynamic_tline_breakpoints,
                            breakpoints: &breakpoints,
                            floor_grid: veriloga_floor_grid,
                            event_restart: EventRestart::capture(
                                t,
                                veriloga_refinement_approach_step,
                                veriloga_chase_root_bound,
                                stagnant_root_landings,
                                model_root_probe_landing,
                            ),
                        },
                        ScheduledCheckpointHistories {
                            bsim3_history: &bsim3_history,
                            bsim4_history: &bsim4_history,
                            mosfet_history: &mosfet_history,
                            jfet_history: &jfet_history,
                            bjt_history: &bjt_history,
                            diode_history: &diode_history,
                            vbic_snapshot_cache: &vbic_snapshot_cache,
                            accepted_integration_runtime_capture:
                                AcceptedIntegrationRuntimeCapture {
                                    linearized_startup: initial_solution_mode
                                        == startup::InitialSolutionMode::LinearizedSeed,
                                    lte_estimator: &lte_estimator,
                                    next_trap_order: trap_order,
                                    next_trapezoid_step,
                                    carried_errors: &carried_errors,
                                    trapgear: fixed_method
                                        .is_none()
                                        .then(|| trapgear.capture_snapshot()),
                                    xyce_static_residual: xyce_static_history.as_deref(),
                                    direct_dae_accepted_q: xyce_direct_accepted_q.as_deref(),
                                    direct_dae_static_residual: xyce_direct_static_history
                                        .as_deref(),
                                    lte_warmup_skips,
                                    force_accept_cooldown,
                                    livelock_streak,
                                    livelock_last_restart_time: livelock_last_restart_t,
                                    accepted_interval_count,
                                    damped_first_solver_call: xyce_damped_first_solver_call,
                                    damped_status: damped_status_checkpoint,
                                    retry_count,
                                    xyce_step_failure_count,
                                    stale_accept_count,
                                    resume_blockers: &runtime_resume_blockers,
                                },
                        },
                        ScheduledCheckpointSink {
                            retained_result_values,
                            retained_scheduled_checkpoint_values:
                                &mut retained_scheduled_checkpoint_values,
                            retained_scheduled_transport_bytes:
                                &mut retained_scheduled_transport_bytes,
                            captured: &mut scheduled_checkpoints,
                            observer: checkpoint_observer,
                        },
                    )?;
                    reinitialize_xyce_breakpoint_histories!(hit_breakpoint, analysis_final_step);
                    if stops_at_capture {
                        tstop = t;
                    }
                    if let Some(monitor) = steady.as_mut()
                        && steady_state::apply(
                            monitor.accept(t, &solution),
                            (t, tstop),
                            &mut breakpoints,
                            &mut rows,
                            &mut result,
                            &mut retained_result_values,
                        )?
                    {
                        tstop = t;
                    }
                }
                if !force_accepted_rejected_lte_step {
                    restore_rejected_transient_nonlinear_state!();
                }
                rejected_attempt_nonlinear_state_scratch = rejected_attempt_nonlinear_state.take();
                total_middle_nanos += middle_phase_start.elapsed().as_nanos();
                continue;
            }

            // Keep ideal source constraints exact before LTE and state updates.
            let projected_voltage_sources = if let Some(load) = network_load.as_ref() {
                circuit.enforce_prescribed_voltage_constraint_values(
                    &mut new_solution,
                    load.source_voltages(),
                    step_time,
                )?
            } else if trial_source_side == crate::circuit::SourceTimeSide::Published {
                circuit.enforce_prescribed_transient_voltage_constraints(
                    &mut new_solution,
                    step_time,
                )?
            } else {
                circuit.enforce_prescribed_transient_voltage_constraints_on_side(
                    &mut new_solution,
                    step_time,
                    trial_source_side,
                )?
            };
            if projected_voltage_sources {
                nonlinear_state_matches_new_solution = false;
            }

            // A converged circuit may attenuate or exactly cancel active
            // sources. Source-to-solution amplitude ratios are not a residual
            // test (and current/voltage source magnitudes have different units).
            stale_accept_count = 0;
            finalize_model_finish_candidate!();

            // Success - reset retry counter only after event-root refinement
            // has had the opportunity to reject this candidate endpoint.
            retry_count = 0;
            event_refinement_retries = 0;
            nonfinite_trial_failure = None;

            // Accept this timestep
            let accepted_from = t;
            t = step_time;
            let mut hit_breakpoint = if let Some(grid) = locked_grid.as_ref() {
                // Land exactly on reference grid points, but allow pending
                // XSPICE events to split a locked interval before the next
                // recorded reference sample.
                if locked_step_lands_on_grid {
                    if !analysis_final_step {
                        t = grid[locked_cursor];
                    }
                    locked_cursor += 1;
                }
                if segment_from_image {
                    accepted_step_hits_breakpoint(
                        landed_device_event,
                        at_breakpoint,
                        breakpoints.at_breakpoint(t),
                    )
                } else {
                    accepted_step_hits_breakpoint(
                        landed_device_event,
                        false,
                        lte_estimator.uses_accepted_solution_reference()
                            && breakpoints.at_breakpoint(t),
                    )
                }
            } else {
                accepted_step_hits_breakpoint(
                    landed_device_event,
                    at_breakpoint,
                    breakpoints.at_breakpoint(t),
                )
            };
            // A locked grid is an external acceptance contract: retain its exact
            // target even when a source breakpoint is within the breakpoint
            // tolerance. Manager-scheduled landings may consume that nearby
            // point without perturbing the prescribed sample time. A refined
            // device root instead retains the source point for a strict follow-up
            // solve because its candidate was evaluated at the root's own time.
            //
            // A landing only is exact too. The step was cut to a discrete
            // activation's own instant, and the discrete half ran its
            // instants up to it against an interval ending there; moved onto
            // a breakpoint inside the merge tolerance, the interval the
            // acceptance reports would start after the accepted point and
            // leave out what the trial ran. From 8 s on that tolerance spans
            // the femtoseconds a 1 fs design schedules apart.
            if hit_breakpoint
                && !landed_device_event
                && !landing_only
                && !has_exact_transient_history
                && !locked_step_lands_on_grid
                && !analysis_final_step
            {
                let snapped = breakpoints.snap_to_breakpoint(t);
                // The endpoint needs its own final-step solve.
                if snapped != tstop {
                    t = snapped;
                }
            }
            // A landing only (`BreakpointManager::lands_without_restart`) is
            // no discontinuity of the analog solution, so it restarts nothing.
            // The step leaving a model's landing resumes the proposal it cut
            // (see `landing_resume` below), and the one leaving a sample of a
            // formula is as short as a restart's.
            let mut landing_resume = None;
            let mut sample_restart = None;
            if hit_breakpoint && !landed_device_event && breakpoints.lands_without_restart(t) {
                hit_breakpoint = false;
                if let Some(step) = veriloga_refinement_approach_step {
                    breakpoints.restore_approach_step(step);
                }
                sample_restart = breakpoints.mark_landing_solved(t);
                landing_resume = (sample_restart.is_none() && !physical_event)
                    .then_some(proposal_before_event_cut);
            }
            if numerical.timestep != TimestepPolicy::Xyce {
                raise_floor_to_accepted_clock(
                    policy_min_dt.max(model_min_dt),
                    t,
                    &mut timestep,
                    &mut circuit,
                    &mut breakpoints,
                );
            }
            bjt::arrival::validate_clock(has_exact_transient_history, step_time, t)?;
            let method_after_step = current_integration_method(&trapgear);
            if circuit.has_nonlinear_devices() && !nonlinear_state_matches_new_solution {
                self.update_transient_nonlinear_devices(
                    &mut circuit,
                    matrix.team(),
                    &new_solution,
                )?;
            }

            total_middle_nanos += middle_phase_start.elapsed().as_nanos();
            let trap_trial_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            let trapezoidal_order_trial = if !first_accepted_transient_step
                && !lte_estimator.uses_accepted_solution_reference()
                && matches!(
                    current_method,
                    IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
                )
                && !hit_breakpoint
            {
                if step_trap_order == 2
                    && !lte_estimator.uses_accepted_solution_reference()
                    && device_truncation_limit.is_some()
                {
                    // The order-2 trial truncation walk is the order-2 device
                    // truncation walk: when this step already ran at order 2,
                    // the candidate limits were just computed above on the
                    // same solution — re-walking every device would derive
                    // the identical numbers.
                    device_truncation_limit.map(|limit| TrapezoidalOrderTrial {
                        limit,
                        promote: Self::should_promote_ngspice_charge_truncation(limit, dt),
                    })
                } else {
                    Self::trapezoidal_order_trial_timestep_limit(
                        &circuit,
                        bsim4_load.as_mut(),
                        &new_solution,
                        step_time,
                        TruncationStep {
                            method: current_method,
                            trap_order: 2,
                            dt,
                            coeff: modified_trapezoidal_coefficients,
                        },
                        is_strictly_linear_transient,
                        &bjt_history,
                        &jfet_history,
                        &diode_history,
                        &mosfet_history,
                        &vdmos_history,
                        &b3soi_history,
                        &bsim3_history,
                        &bsim4_history,
                        VoltageLteConfig {
                            estimator: &lte_estimator,
                            excluded_nodes: &voltage_lte_excluded_nodes,
                            xyce_excluded_indices: &xyce_lte_excluded_indices,
                        },
                        &vbic_snapshot_cache,
                        NgspiceTruncationTolerances {
                            reltol: transient_lte_reltol,
                            current_abstol: self.current_abstol(),
                            charge_abstol: self.charge_abstol(),
                            trtol: self.transient_trtol(),
                        },
                        trial_phase_context,
                    )
                }
            } else {
                None
            };
            total_trap_trial_nanos += trap_trial_phase_start.elapsed().as_nanos();

            // Once retained, F(x)-B(t) must describe the latest accepted point
            // even while TrapGear uses Gear2. Returning to OneStep with an old
            // residual injects stale terminal currents and can collapse LTE
            // recovery. The same rule applies to the force-accept path above.
            let capture_xyce_static_history = size > 0
                && numerical.timestep == TimestepPolicy::Xyce
                && !uses_direct_xyce_dae
                && (xyce_static_history.is_some()
                    || xyce_one_step_order2
                    || xyce_promotes_order_two);
            let mut xyce_static_history_candidate = None;
            if uses_direct_xyce_dae {
                capture_direct_xyce_histories(
                    &circuit,
                    &new_solution,
                    t,
                    xyce_direct_vectors
                        .as_mut()
                        .expect("direct Xyce DAE vectors are allocated for the gated path"),
                    xyce_direct_q_candidate
                        .as_mut()
                        .expect("direct Xyce Q scratch is allocated for the gated path"),
                    xyce_direct_static_candidate
                        .as_mut()
                        .expect("direct Xyce static scratch is allocated for the gated path"),
                )
                .map_err(SimulationError::Circuit)?;
            }
            let acceptance_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            let has_external_models =
                circuit.has_xspice_devices() || circuit.has_any_veriloga_devices();
            let outgoing_event = if physical_event {
                Some(self.prepare_physical_event(
                    &circuit,
                    &bjt_history,
                    state_commit::physical_event::PhysicalEventStep {
                        diode_history: &diode_history,
                        integration_coefficients: Some(&coeff),
                        incoming: &new_solution,
                        time: t,
                        dt,
                        phase_events:
                            state_commit::physical_event::PhysicalEventOrders::FromCauses {
                                sources: physical_sources.as_ref().expect("physical source owner"),
                                accepted_time: step_started_at,
                                landing_from: physical_landing.map_or(t, |landing| landing.from),
                                longest_step: max_step,
                            },
                    },
                    &physical_options,
                    physical_flux_tolerance,
                    abort,
                )?)
            } else {
                None
            };
            // The step that ends at an event publishes its own solution, the
            // left limit; the integration leaves the event from the outgoing
            // state.
            let mut left_limit = if outgoing_event.is_some() {
                Some(
                    self.accept_left_limit_copy(
                        left_limit::LeftLimitStep {
                            circuit: &circuit,
                            matrix: &mut matrix,
                            incoming: &new_solution,
                            time: t,
                            dt,
                            coefficients: &coeff,
                            xyce_one_step_order2,
                            baseline_diag_gmin: transient_baseline_diag_gmin,
                            initial_step: analysis_initial_step,
                            final_step: analysis_final_step,
                            retained_transport_bytes: retained_scheduled_transport_bytes,
                            histories: TransientDeviceHistories {
                                bjt: &mut bjt_history,
                                jfet: &mut jfet_history,
                                diode: &mut diode_history,
                                mosfet: &mut mosfet_history,
                                vdmos: &mut vdmos_history,
                                b3soi: &mut b3soi_history,
                                bsim3: &mut bsim3_history,
                                bsim4: &mut bsim4_history,
                            },
                            bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                            snapshots: AcceptedReactiveSnapshots {
                                physical_event: None,
                                left_limit_observation: true,
                                bjt_phase: trial_phase_context,
                                xyce_one_step_order2,
                                vbic_snapshots: Some(vbic_snapshot_cache.as_slice()),
                                capacitor_accepted_states: capacitor_accepted_states_valid
                                    .then_some(capacitor_accepted_states_scratch.as_slice()),
                                mosfet_caps: mosfet_caps_valid
                                    .then_some(mosfet_caps_scratch.as_slice()),
                                bsim4_charges: None,
                                network_load: None,
                                suppress_gate_charge_history: suppress_gate_charge,
                                tline_dc_refs: &tline_dc_refs,
                                coupled_tline_refs: &coupled_tline_refs,
                            },
                            breakpoints: &breakpoints,
                            tstop,
                            pending_dynamic_breakpoints: &pending_dynamic_tline_breakpoints,
                        },
                        abort,
                    )?,
                )
            } else {
                None
            };
            if let Some(event) = &outgoing_event {
                new_solution.clone_from(&event.state().solution);
            }
            let impulse_observation = outgoing_event
                .as_ref()
                .map(|event| {
                    let pending_sample_values = capture_plan
                        .analog_values_per_sample()
                        .saturating_add(result.store_traces.len())
                        .saturating_add(result.device_op_traces.len())
                        .saturating_add(1);
                    physical_impulse_plan
                        .as_ref()
                        .ok_or_else(|| {
                            SimulationError::Circuit(
                                "physical current observation plan is missing".into(),
                            )
                        })?
                        .prepare(
                            &mut result,
                            rows.time(),
                            event,
                            retained_result_values
                                .saturating_add(retained_scheduled_checkpoint_values)
                                .saturating_add(pending_sample_values),
                            &self.config.resource_limits,
                            abort,
                        )
                })
                .transpose()?;
            let accepted_phase_context = outgoing_event
                .as_ref()
                .map_or(trial_phase_context, |event| event.phase_context());
            // A source corner here reaches an `absdelay` output one delay
            // later; the delay lands a point on it.
            if veriloga_source_corners.is_some() {
                circuit.set_veriloga_source_corner(t, at_source_corner(t))?;
            }
            let (model_discontinuity, static_history) = self.accept_transient_models(
                abort,
                &mut circuit,
                &mut matrix,
                &mut new_solution,
                t,
                dt,
                &coeff,
                xyce_one_step_order2,
                capture_xyce_static_history,
                transient_baseline_diag_gmin,
                analysis_initial_step,
                analysis_final_step,
                Some(acceptance::NativeHistoryAcceptance {
                    retained_transport_bytes: retained_scheduled_transport_bytes,
                    histories: TransientDeviceHistories {
                        bjt: &mut bjt_history,
                        jfet: &mut jfet_history,
                        diode: &mut diode_history,
                        mosfet: &mut mosfet_history,
                        vdmos: &mut vdmos_history,
                        b3soi: &mut b3soi_history,
                        bsim3: &mut bsim3_history,
                        bsim4: &mut bsim4_history,
                    },
                    bsim4_trnqs_coeff: &bsim4_trnqs_coeff,
                    snapshots: AcceptedReactiveSnapshots {
                        physical_event: outgoing_event.as_ref(),
                        left_limit_observation: false,
                        bjt_phase: accepted_phase_context,
                        xyce_one_step_order2,
                        vbic_snapshots: Some(vbic_snapshot_cache.as_slice()),
                        capacitor_accepted_states: capacitor_accepted_states_valid
                            .then_some(capacitor_accepted_states_scratch.as_slice()),
                        mosfet_caps: mosfet_caps_valid.then_some(mosfet_caps_scratch.as_slice()),
                        bsim4_charges: bsim4_load.as_ref().and_then(Bsim4TransientLoad::charges),
                        network_load: network_load.as_ref(),
                        suppress_gate_charge_history: suppress_gate_charge,
                        tline_dc_refs: &tline_dc_refs,
                        coupled_tline_refs: &coupled_tline_refs,
                    },
                    scheduling: ReactiveBreakpointScheduling {
                        breakpoints: &mut breakpoints,
                        tstop,
                        voltage_reltol: self.voltage_reltol(),
                        current_abstol: self.current_abstol(),
                    },
                    sink: DynamicBreakpointSink {
                        pending_dynamic_breakpoints: &mut pending_dynamic_tline_breakpoints,
                    },
                }),
            )?;
            next_trapezoid_step = trapezoid_step.after(circuit.module_charge_rings());
            #[cfg(feature = "veriloga")]
            carried_errors.accept(&mut circuit, step_time, dt);
            if let Some(observation) = impulse_observation {
                retained_result_values =
                    retained_result_values.saturating_add(observation.commit());
            }
            total_acceptance_nanos += acceptance_phase_start.elapsed().as_nanos();
            let tail_phase_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            if let Some(history) = static_history {
                xyce_static_history_candidate = Some(history);
            }
            if has_external_models {
                Self::collect_xspice_runtime_breakpoints(
                    &mut circuit,
                    &mut breakpoints,
                    t,
                    (tstop, max_step),
                    true,
                )?;
            }
            (
                pending_veriloga_event_time,
                pending_analog_model_event,
                pending_landing_serves_activation,
            ) = accepted_veriloga_event_time(
                &mut circuit,
                &mut veriloga_floor_grid,
                (t, false),
                timestep.hard_min_dt(),
                (tstop, max_step),
                breakpoints.next_after(t),
            )?;
            if analysis_final_step {
                Self::publish_pending_model_finish(abort, pending_model_finish.take())?;
            }
            if Self::deliver_accepted_analog_tasks(
                &mut circuit,
                abort,
                crate::ModelFinishPoint::Transient { time: t },
            )? {
                tstop = t;
            }
            // `$discontinuity` is an accepted boundary event. Fold it into
            // the same restart contract as source and operator breakpoints so
            // Trap/Gear and LTE history are reset, not merely the next `dt`.
            // A sampled-and-held input's new sample resets them too, but the
            // step leaving the point is the controller's: the hold changes at
            // every accepted point, by an amount of the order of the step, and
            // no instant of its own is there to be resolved
            // (`ModelDiscontinuity::SampledHold`).
            let restarts_step =
                hit_breakpoint || model_discontinuity == crate::circuit::ModelDiscontinuity::Step;
            hit_breakpoint |= model_discontinuity.restarts_integration();

            if fixed_method.is_none() {
                if hit_breakpoint {
                    trapgear.restart_from(&new_solution);
                } else {
                    trapgear.update(&new_solution, dt);
                }
            }
            if lte_estimator.uses_accepted_solution_reference() {
                lte_estimator.record_with_order(
                    &new_solution,
                    new_solution.len(),
                    dt,
                    xyce_history_order,
                );
                if hit_breakpoint {
                    lte_estimator.restart_history_from(&new_solution);
                }
                lte_estimator
                    .set_method_order(effective_method_order(method_after_step, step_trap_order));
            } else {
                // Commit predictor-local history after XSPICE has projected
                // accepted voltage outputs into the solution vector.
                lte_estimator.record(&new_solution, dt);
                // A held noise sample changes at the first point after its
                // boundary, not at the boundary breakpoint, whose solution
                // still carries the sample it closes. The history the
                // breakpoint restarted therefore straddles the step, and the
                // next estimate extrapolates the jump: every sample of a deck
                // on the generic voltage estimate walked the step down a dozen
                // halvings to the femtoseconds.
                let noise_sample_stepped = circuit
                    .transient_device_noise()
                    .is_some_and(|plan| plan.held_sample_steps(accepted_from, t));
                if hit_breakpoint || ideal_switch_stepped || noise_sample_stepped {
                    // Restart the predictor with the integrator, for the reason
                    // spelled out at the force-accepted acceptance above: history
                    // from before a discontinuity predicts a solution the next
                    // step never had, and the estimate that follows falls with
                    // the candidate width rather than with its cube, so the
                    // controller answers it by shrinking to the solver floor.
                    // An ideal switch's change of state steps the solution the
                    // same way, and so does a new held noise sample. Neither
                    // steps a reactive state, whose charges are continuous
                    // across it, so the integrator runs on through it, as
                    // ngspice's does.
                    lte_estimator.restart_history_from(&new_solution);
                }
                lte_estimator
                    .set_method_order(effective_method_order(method_after_step, step_trap_order));
            }
            if hit_breakpoint {
                xyce_lte_restart_first_step = lte_estimator.uses_accepted_solution_reference();
            }
            xyce_step_failure_count = 0;

            solution.clone_from(&new_solution);
            // Spectre practice: the injected noise densities follow the
            // instantaneous bias. Re-derive them from the point just accepted
            // so the next step's stamp carries this bias, and never from a
            // candidate the solver may still reject.
            if let Some(runtime) = transient_noise.as_mut() {
                runtime.refresh_and_schedule(
                    &mut circuit,
                    &solution,
                    t,
                    abort,
                    &mut breakpoints,
                    tstop,
                )?;
            }
            if let Some(history) = xyce_static_history_candidate {
                xyce_static_history = Some(history);
            }
            if uses_direct_xyce_dae {
                xyce_direct_accepted_q
                    .as_mut()
                    .expect("direct Xyce Q history is allocated for the gated path")
                    .copy_from_slice(
                        xyce_direct_q_candidate
                            .as_deref()
                            .expect("direct Xyce Q scratch is allocated for the gated path"),
                    );
                xyce_direct_static_history
                    .get_or_insert_with(|| vec![0.0; size])
                    .copy_from_slice(
                        xyce_direct_static_candidate
                            .as_deref()
                            .expect("direct Xyce static scratch is allocated for the gated path"),
                    );
            }

            accepted_interval_count = accepted_interval_count.checked_add(1).ok_or_else(|| {
                SimulationError::Circuit("transient accepted-interval count overflowed".to_string())
            })?;

            // Store results
            if !current_limits.is_empty() {
                current_limits::accept(
                    &mut current_limits,
                    current_limits::LimitPoint {
                        matrix: &mut matrix,
                        physical: left_limit.is_some(),
                        time: t,
                        side: trial_source_side,
                        options: &physical_options,
                        flux_tolerance: physical_flux_tolerance,
                    },
                    &mut circuit,
                    &solution,
                    &derived_branch_currents,
                    &diode_history,
                    abort,
                )?;
            }
            let (row_circuit, row_solution, row_sources) = match left_limit.as_mut() {
                Some(row) => (
                    &mut *row.circuit,
                    row.solution.as_slice(),
                    TransientSampleSources {
                        source_side: trial_source_side,
                        mosfet_history: &row.mosfet,
                        jfet_history: &row.jfet,
                        bjt_history: &row.bjt,
                        diode_history: &row.diode,
                        charges: ChargeHistories {
                            vdmos: &row.vdmos,
                            b3soi: &row.b3soi,
                            bsim3: &row.bsim3,
                            bsim4: &row.bsim4,
                        },
                    },
                ),
                None => (
                    &mut circuit,
                    solution.as_slice(),
                    TransientSampleSources {
                        source_side: trial_source_side,
                        mosfet_history: &mosfet_history,
                        jfet_history: &jfet_history,
                        bjt_history: &bjt_history,
                        diode_history: &diode_history,
                        charges: ChargeHistories {
                            vdmos: &vdmos_history,
                            b3soi: &b3soi_history,
                            bsim3: &bsim3_history,
                            bsim4: &bsim4_history,
                        },
                    },
                ),
            };
            let output_start = DiagnosticTimer::start(diagnostic_timing_enabled);
            record_accepted_row!(row_circuit, row_solution, t, dt, row_sources);
            total_output_nanos += output_start.elapsed().as_nanos();
            if let Some(meter) = energy.as_mut() {
                meter.accept(
                    t,
                    row_circuit,
                    row_solution,
                    row_sources,
                    effective_companion_method,
                )?;
            }
            if left_limit.is_some() {
                // The copy closed its step; the restart state closes it too.
                circuit.accept_generic_switch_transient_step();
                // The next step leaves from the restart state, not from the row.
                if let Some(meter) = energy.as_mut() {
                    meter.leave_from(
                        t,
                        &mut circuit,
                        &solution,
                        TransientSampleSources {
                            source_side: SourceTimeSide::RightLimit,
                            mosfet_history: &mosfet_history,
                            jfet_history: &jfet_history,
                            bjt_history: &bjt_history,
                            diode_history: &diode_history,
                            charges: ChargeHistories {
                                vdmos: &vdmos_history,
                                b3soi: &b3soi_history,
                                bsim3: &bsim3_history,
                                bsim4: &bsim4_history,
                            },
                        },
                    )?;
                }
            }
            published_row_is_not_restart_state = left_limit.is_some();
            matrix.close_newton_solve();
            commit_accepted_row!(&mut circuit, t);
            // As on the force-accepted path: the run stops after its next
            // step is proposed and checkpointed.
            let stops_at_capture = match state_capture {
                Some(capture) => capture.offer(
                    t,
                    &circuit,
                    &solution,
                    &matrix,
                    (
                        Some(state_capture::AcceptedStep {
                            step: t - accepted_from,
                            coefficients: coeff,
                            follows: switch_crossings
                                .follows(accepted_from, t)
                                .max(cut_short(locked_cut_end, t)),
                            dated_by: switch_crossings.dated_by(accepted_from),
                            dated_logic: switch_crossings.dated_logic(accepted_from),
                            restart: step_restarts,
                        }),
                        breakpoints.merge_tolerance(),
                    ),
                )?,
                None => false,
            };
            if first_accepted_transient_step {
                let span_ceiling = xyce_breakpoint_span_ceiling.ceiling();
                let accepted_max_step = device_steps
                    .limit(&circuit, t, hinted_max_step)
                    .min(span_ceiling.unwrap_or(Value::INFINITY));
                timestep.set_max_dt(accepted_max_step);
                let next_dt = if xyce_iteration_error_control {
                    (dt * lte_scale).min(accepted_max_step)
                } else if lte_estimator.uses_accepted_solution_reference() {
                    // Xyce does not test LTE on the first successful transient
                    // step (`TESTFIRSTSTEP=false`), then applies its normal
                    // maximum 2x growth before later breakpoint/device caps.
                    (dt * 2.0).min(accepted_max_step)
                } else {
                    // Preserve ngspice's initial repeated-delta behavior for
                    // native predictor-local control.
                    dt
                };
                timestep.force_step(next_dt);
            } else {
                let span_ceiling = xyce_breakpoint_span_ceiling.ceiling();
                let accepted_max_step = device_steps
                    .limit(&circuit, t, hinted_max_step)
                    .min(span_ceiling.unwrap_or(Value::INFINITY));
                timestep.set_max_dt(accepted_max_step);
                if xyce_iteration_error_control {
                    // The LTE recovery helper floors an accepted Xyce shrink
                    // at 0.25. ERROPTION=1 instead requires the full /8 when
                    // the accepted solve exceeded NLMAX.
                    timestep.force_step((dt * lte_scale).min(accepted_max_step));
                } else {
                    let source_activity_growth_cap_enabled =
                        Self::should_apply_active_source_recovery_cap(force_accept_cooldown);
                    // Only the cap reads how far the sources moved.
                    let expected_source_delta = if source_activity_growth_cap_enabled {
                        Self::max_expected_source_delta(
                            &circuit,
                            step_started_at,
                            source_activity_end,
                        )
                    } else {
                        0.0
                    };
                    Self::recover_timestep_after_accepted_step(
                        &mut timestep,
                        &lte_estimator,
                        &new_solution,
                        truncation_step,
                        accepted_max_step,
                        SourceActivityRecovery {
                            is_strictly_linear_transient,
                            expected_source_delta,
                            source_activity_growth_cap_enabled,
                            accepted_scale: Some(lte_scale),
                        },
                    );
                }
            }
            // A landing only moved nothing analog, so the step leaving it is
            // the one the controller proposed before the landing cut it, as if
            // the event were not there apart from its point: the controller's
            // own growth from the cut width would climb back one doubling per
            // point, more points than the restart a landing replaces. It is a
            // proposal like any other. The limits below cap it (a truncation
            // limit only where an error term set it under the growth ceiling,
            // as after an event's restart), the next step's breakpoint and
            // events cut it, and its own error and Newton tests refuse it. A
            // restart at the point, a model's or a switch's, takes the
            // restart's step instead.
            if hit_breakpoint || restarts_step || switch_crossings.landed_at(step_time) {
                landing_resume = None;
            }
            resume_after_landing(&mut timestep, landing_resume);
            leave_sample(
                &mut timestep,
                sample_restart,
                veriloga_refinement_approach_step,
            );
            // The completion of a zero-duration edge: its width is the edge's
            // realization, and the step after it resumes the restart the
            // edge's landing proposed (`BreakpointManager::replace_edge_completions`).
            let mut edge_completion_resume = None;
            if restarts_step {
                if !landed_device_event
                    && model_discontinuity == crate::circuit::ModelDiscontinuity::Step
                {
                    breakpoints.finish_withdrawn_edge(t, proposal_before_event_cut);
                }
                edge_completion_resume = breakpoints.edge_completion_resume(t);
                let approach = veriloga_refinement_approach_step;
                if let Some(step) = approach {
                    breakpoints.restore_approach_step(step);
                }
                let restart_dt = if landed_device_event
                    || model_discontinuity == crate::circuit::ModelDiscontinuity::Step
                {
                    breakpoints.mark_external_breakpoint_solved(
                        t,
                        approach.map_or(dt, |step| step.max(dt)),
                    )
                } else {
                    breakpoints.mark_breakpoint_solved(t)
                };
                // Landing on a physical clock clips an otherwise valid
                // proposal. The outgoing state has its own solved rates;
                // restore the interrupted proposal and test its new interval.
                let restart_dt = if physical_event {
                    approach.unwrap_or(dt)
                } else {
                    restart_dt
                };
                let span_ceiling =
                    xyce_breakpoint_span_ceiling.anchor(t, breakpoints.next_after(t), tstop);
                let restarted_max_step = device_steps
                    .limit(&circuit, t, hinted_max_step)
                    .min(span_ceiling.unwrap_or(Value::INFINITY));
                timestep.set_max_dt(restarted_max_step);
                // Xyce's completeStep leaves the step that landed on the stop
                // time as it was (`stopTime - currentTime < minTimeStep`,
                // N_TIA_OneStep.C:2242), and the restart then takes the
                // smaller of that step and a tenth of the one the breakpoint
                // interrupted (N_TIA_OneStep.C:1719, :1738-1741). Its growth
                // proposal for the landing step never reaches the restart.
                let landing_dt = if lte_estimator.uses_accepted_solution_reference()
                    && !landed_device_event
                    && !physical_event
                {
                    dt
                } else {
                    timestep.dt()
                };
                let controller_dt = approach
                    .into_iter()
                    .chain(edge_completion_resume)
                    .reduce(Value::max)
                    .map_or(landing_dt, |step| step.max(landing_dt));
                let restart = restart_dt.min(controller_dt).min(restarted_max_step);
                // A landing that resolved its root restarts as above. One that
                // fired nothing resumes inside the bracket its chase measured.
                let unresolved_bracket = veriloga_chase_root_bound
                    .filter(|bound| *bound - t >= timestep.hard_min_dt())
                    .filter(|_| {
                        landed_device_event
                            && circuit.veriloga_landing_left_root_unresolved(accepted_from)
                    });
                if unresolved_bracket.is_none() {
                    veriloga_chase_root_bound = None;
                }
                timestep
                    .force_step(unresolved_bracket.map_or(restart, |bound| restart.min(bound - t)));
            }
            if hit_breakpoint
                && !lte_estimator.uses_accepted_solution_reference()
                && !circuit.vdmoses.is_empty()
            {
                lte_warmup_skips = lte_warmup_skips.max(2);
            }
            if !landed_device_event {
                // A step that is not one of the chase's own landings ends it,
                // whether or not it hit a breakpoint: a chase that resolved
                // its root away from one must not raise a later restart.
                veriloga_refinement_approach_step = None;
                veriloga_chase_root_bound = None;
                stagnant_root_landings = 0;
            }
            if locked_grid.is_none()
                && !physical_event
                && let Some(control) = phase_step_control
                && control.next_step.is_finite()
                && control.next_step < timestep.dt()
            {
                timestep.force_step(control.next_step.max(timestep.hard_min_dt()));
            }
            // Every device truncation limit opens at `2 * dt` — `CKTtrunc`'s
            // growth ceiling, which measures how far the controller may stretch
            // a width it chose itself. A scheduled event's landing did not
            // choose its width: the event cut the interval, and the restart
            // above already measures from the proposal the event interrupted.
            // Letting the ceiling of the cut width cap that restart undoes it
            // exactly where the cut is smallest — a landing one hard minimum
            // past an A/D threshold the solver had just landed on (deck A's
            // `a_adc` at 48.48 ps) hands the next step 2e-20 s, and the
            // controller doubles out of the floor one accepted point at a
            // time. So on such a landing only a limit an error term set below
            // that ceiling caps the restart. Physical clocks keep the rule
            // they share with ngspice. A zero-duration edge's completion is
            // the same kind of landing: its width is the edge's realization.
            let growth_ceiling_of_an_event_cut = |limit: Value| {
                (landed_device_event
                    || edge_completion_resume.is_some()
                    || landing_resume.is_some())
                    && !physical_event
                    && limit >= 2.0 * dt
            };
            // With ngspice stepping an accepted order-one step takes its next
            // width from the order-two truncation, whether or not that promotes
            // the order (dctran.c:820-833): the second CKTtrunc replaces the
            // first one's answer, so the order-one charge limit that accepted
            // this step caps nothing after it. The limits outside the charge
            // truncation still hold.
            let next_step_truncation_limit = if numerical.timestep == TimestepPolicy::Ngspice
                && step_trap_order == 1
                && let Some(trial) = trapezoidal_order_trial
            {
                Self::min_truncation_limit(Some(trial.limit), non_charge_truncation_limit)
            } else {
                candidate_truncation_limit
            };
            if !xyce_iteration_error_control
                && !first_accepted_transient_step
                && let Some(limit) = next_step_truncation_limit
                && !growth_ceiling_of_an_event_cut(limit)
            {
                Self::hold_next_step_to(&mut timestep, limit);
            }
            // Only the smooth native trapezoidal path has an interpolation
            // budget and a phase estimate. Use the same independent charge
            // and flux histories as its two truncation walks. A coupling,
            // nonlinear core, locked mesh or discontinuity stays under its
            // own controller. No rejected trial reaches this proposal.
            if interpolation_relative.is_some()
                && is_strictly_linear_transient
                && step_trap_order == 2
                && capacitor_truncation_limit.is_some()
                && inductor_truncation_limit.is_some()
                && !restarts_step
                && let Some(width) = phase_step::limit(
                    &circuit,
                    previous_span,
                    dt,
                    transient_lte_abstol,
                    self.current_abstol(),
                )
            {
                Self::hold_next_step_to(&mut timestep, width);
            }
            // Verilog-A `$bound_step(0)` requests the solver's smallest
            // supported step. Invalid negative/non-finite requests fail in
            // the device API rather than disappearing here.
            if circuit.has_any_veriloga_devices()
                && let Some(bound) = circuit
                    .veriloga_timestep_bound()
                    .map_err(SimulationError::Circuit)?
                    .map(|bound| {
                        reconciled_model_bound(
                            t,
                            bound,
                            pending_veriloga_event_time,
                            timestep.hard_min_dt(),
                        )
                    })
                && bound.max(timestep.hard_min_dt()) < timestep.dt()
            {
                timestep.force_step(bound.max(timestep.hard_min_dt()).min(max_step));
            }
            if first_accepted_transient_step
                && matches!(
                    current_method,
                    IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
                )
            {
                trap_order = xyce_startup_or_restart_order(xyce_min_order);
            } else if matches!(
                current_method,
                IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
            ) {
                // The trial weighs an order by the step it would let the run
                // take next. A segment's steps are given, so there it could
                // only make the map jump where a moved start changes the
                // choice.
                let should_promote = if lte_estimator.uses_accepted_solution_reference() {
                    xyce_promotes_order_two
                } else {
                    segment_from_image || trapezoidal_order_trial.is_some_and(|trial| trial.promote)
                };
                trap_order = Self::next_trapezoidal_order_after_accepted_step(
                    step_trap_order,
                    hit_breakpoint,
                    should_promote,
                );
                if hit_breakpoint {
                    trap_order = xyce_startup_or_restart_order(xyce_min_order);
                }
                if let Some(trial) = trapezoidal_order_trial
                    && !(landing_resume.is_some() && growth_ceiling_of_an_event_cut(trial.limit))
                {
                    Self::hold_next_step_to(&mut timestep, trial.limit);
                }
            } else if current_method == IntegrationMethod::Gear2
                && lte_estimator.uses_accepted_solution_reference()
            {
                trap_order = Self::next_trapezoidal_order_after_accepted_step(
                    step_trap_order,
                    hit_breakpoint,
                    xyce_promotes_order_two,
                );
                if hit_breakpoint {
                    trap_order = xyce_startup_or_restart_order(xyce_min_order);
                }
            } else if physical_sources.is_some() && run_method == IntegrationMethod::Gear2 {
                // A retry of the first BE interval may have stored order one.
                // Native fixed Gear2 resumes order two after that interval;
                // a new physical event is identified by its reset history.
                trap_order = 2;
            } else if current_method == IntegrationMethod::Gear2 {
                // Gear leaves a breakpoint at order one, as ngspice cuts the
                // order there for every method, and resumes order two after
                // that interval. An order-two charge estimate on the first
                // interval reaches back across the corner, which dilutes it
                // into a step far wider than the edge allows.
                trap_order = Self::next_trapezoidal_order_after_accepted_step(
                    step_trap_order,
                    hit_breakpoint,
                    true,
                );
            }
            // A step landed short of a switch's crossing ends where the
            // switch still holds its state. It changes at the start of the
            // next step, which leaves at order one as a breakpoint's does, so
            // no step averages the slopes on both sides of the change. The
            // steps after it resume the order held here, or a breakpoint's.
            restart_pending = hit_breakpoint || switch_crossings.landed_at(step_time);
            if switch_crossings.landed_at(step_time) {
                switch_crossings.hold_order(step_time, trap_order);
                trap_order = xyce_startup_or_restart_order(xyce_min_order);
            } else if let Some(order) = switch_crossings.next_order(accepted_from, step_time)
                && !hit_breakpoint
            {
                trap_order = order;
            }

            lte_estimator.set_method_order(effective_method_order(current_method, trap_order));

            analysis_first_step_pending = false;
            if xyce_lte_restart_first_step && !hit_breakpoint {
                xyce_lte_restart_first_step = false;
            }

            lte_warmup_skips = lte_warmup_skips.saturating_sub(1);
            // An accepted point is one of the recovery events the force-accept
            // budget counts, and spending it here is what disarms the recovery
            // caps after an LTE-exhaustion force-accept in a run that never
            // fails Newton again — the Newton retry arm alone kept them on to
            // `tstop`. The force-accept path above re-arms the budget instead
            // of reaching this line, so a force-accepted point never spends it.
            force_accept_cooldown =
                Self::force_accept_cooldown_after_recovery_event(force_accept_cooldown);
            accepted_point_guards!(
                dt,
                accepted_point_schedule(
                    &circuit,
                    step_started_at,
                    t,
                    timestep.hard_min_dt(),
                    livelock_dt_ceiling,
                )
            );
            debug_assert_eq!(retry_count, 0);
            debug_assert_eq!(xyce_step_failure_count, 0);
            debug_assert_eq!(stale_accept_count, 0);
            debug_assert!(!circuit.xyce_core_trial_invalid());
            let scheduled_checkpoint_times = schedule_at(stops_at_capture);
            let checkpoint_due = Self::scheduled_checkpoint_is_due(
                scheduled_checkpoint_times,
                scheduled_checkpoint_cursor,
                t,
            );
            // A run restored here has no factors to go on with.
            if checkpoint_due && let Some(load) = &mut network_load {
                load.forget_factors();
            }
            if checkpoint_due && let Some(load) = &bsim4_load {
                load.record_linearizations(&circuit, &mut bsim4_history);
            }
            let runtime_resume_blockers = if checkpoint_due {
                Self::exact_integration_runtime_resume_blockers(&circuit, accepted_interval_count)
            } else {
                Vec::new()
            };
            let damped_status_checkpoint = if checkpoint_due {
                xyce_damped_status
                    .as_ref()
                    .map(|status| status.capture_accepted_boundary_checkpoint())
                    .transpose()
                    .map_err(SimulationError::Circuit)?
            } else {
                None
            };
            if fft_recorder.is_some() {
                fft_history = fft::HistoryRecorder::accepted(
                    &mut fft_recorder,
                    &rows,
                    &result,
                    netlist,
                    checkpoint_due || stops_at_capture || t >= requested_stop,
                    abort,
                )?;
            }
            self.capture_scheduled_checkpoint_if_due(
                ScheduledCheckpointPoint {
                    scheduled_times: scheduled_checkpoint_times,
                    cursor: &mut scheduled_checkpoint_cursor,
                    checkpoint_netlist,
                    accepted_time: t,
                    design_finished: abort
                        .model_control()
                        .is_some_and(|control| control.is_finished()),
                },
                ScheduledCheckpointIdentity {
                    fingerprint,
                    netlist_identity: &netlist_identity,
                    restart_identity: &restart_identity,
                    simulation_identity: &simulation_identity,
                },
                ScheduledCheckpointState {
                    fft_history: fft_history.as_ref(),
                    solution: &solution,
                    published: published_row_is_not_restart_state.then(|| rows.published(&result)),
                    circuit: &circuit,
                    matrix: &matrix,
                    startup_mode,
                },
                ScheduledCheckpointIntegration {
                    integration_max_step: max_step,
                    integration_continuation: Some(ProposedIntegrationContinuation {
                        next_step: timestep.dt(),
                        breakpoint_span_ceiling: xyce_breakpoint_span_ceiling.ceiling(),
                        controller_max_step: timestep.max_dt(),
                        analysis_first_step_pending,
                        xyce_breakpoint_restart_pending: xyce_lte_restart_first_step,
                    }),
                    integration_stop_time: tstop,
                    pending_tline_arrivals: &pending_dynamic_tline_breakpoints,
                    breakpoints: &breakpoints,
                    floor_grid: veriloga_floor_grid,
                    event_restart: EventRestart::capture(
                        t,
                        veriloga_refinement_approach_step,
                        veriloga_chase_root_bound,
                        stagnant_root_landings,
                        model_root_probe_landing,
                    ),
                },
                ScheduledCheckpointHistories {
                    bsim3_history: &bsim3_history,
                    bsim4_history: &bsim4_history,
                    mosfet_history: &mosfet_history,
                    jfet_history: &jfet_history,
                    bjt_history: &bjt_history,
                    diode_history: &diode_history,
                    vbic_snapshot_cache: &vbic_snapshot_cache,
                    accepted_integration_runtime_capture: AcceptedIntegrationRuntimeCapture {
                        linearized_startup: initial_solution_mode
                            == startup::InitialSolutionMode::LinearizedSeed,
                        lte_estimator: &lte_estimator,
                        next_trap_order: trap_order,
                        next_trapezoid_step,
                        carried_errors: &carried_errors,
                        trapgear: fixed_method.is_none().then(|| trapgear.capture_snapshot()),
                        xyce_static_residual: xyce_static_history.as_deref(),
                        direct_dae_accepted_q: xyce_direct_accepted_q.as_deref(),
                        direct_dae_static_residual: xyce_direct_static_history.as_deref(),
                        lte_warmup_skips,
                        force_accept_cooldown,
                        livelock_streak,
                        livelock_last_restart_time: livelock_last_restart_t,
                        accepted_interval_count,
                        damped_first_solver_call: xyce_damped_first_solver_call,
                        damped_status: damped_status_checkpoint,
                        retry_count,
                        xyce_step_failure_count,
                        stale_accept_count,
                        resume_blockers: &runtime_resume_blockers,
                    },
                },
                ScheduledCheckpointSink {
                    retained_result_values,
                    retained_scheduled_checkpoint_values: &mut retained_scheduled_checkpoint_values,
                    retained_scheduled_transport_bytes: &mut retained_scheduled_transport_bytes,
                    captured: &mut scheduled_checkpoints,
                    observer: checkpoint_observer,
                },
            )?;
            reinitialize_xyce_breakpoint_histories!(hit_breakpoint, analysis_final_step);
            if stops_at_capture {
                tstop = t;
            }
            if let Some(monitor) = steady.as_mut()
                && steady_state::apply(
                    monitor.accept(t, &solution),
                    (t, tstop),
                    &mut breakpoints,
                    &mut rows,
                    &mut result,
                    &mut retained_result_values,
                )?
            {
                tstop = t;
            }
            rejected_attempt_nonlinear_state_scratch = rejected_attempt_nonlinear_state.take();
            total_tail_nanos += tail_phase_start.elapsed().as_nanos();
        }

        if !rows.stopped() && !transient_horizon_reached(numerical.timestep, t, tstop) {
            log::error!(
                "Transient terminated early at t={:.6e}s / {:.6e}s after {} step attempts",
                t,
                tstop,
                total_step_attempts
            );
            return Err(SimulationError::ConvergenceFailed(total_step_attempts));
        }

        // The rows a run kept in memory become its time and waveform columns.
        // Every change the traces still hold goes to the sink.
        if let Some(events) = sink_events.as_mut() {
            rows.start()?;
            events.finish(&mut rows, &mut result)?;
        }
        rows.fill_result(&mut result);
        if let Some(saved) = saved_device_ops {
            result.unsaved_device_ops = saved.unsaved();
        }
        result.steady_state = steady.as_ref().map(|monitor| monitor.report(t));
        result.energy = energy
            .map(|meter| meter.finish(result.steady_state.as_ref(), &netlist.options.efficiency));
        let steady_ended = steady
            .as_ref()
            .is_some_and(steady_state::SteadyStateMonitor::ended);
        log::info!("Transient complete: {} time points computed", rows.points());
        if let Some(runtime) = &transient_noise {
            log::info!(
                "Transient noise complete: {} source(s) re-derived at {} of {} accepted points",
                runtime.source_count(),
                runtime.refresh_count(),
                rows.points()
            );
        }
        if let Some(message) = circuit.take_xspice_evaluation_error() {
            return Err(SimulationError::Circuit(format!(
                "Code-model evaluation failed: {message}"
            )));
        }
        let transient_wall = transient_wall_start.elapsed();
        log::debug!(
            "Transient Newton phases: {} step attempts ({} quiet), {} Newton iterations, {} merit trials, {} merit retries, {} failed attempts (v={} d={} r={}), top {:.3}s, setup {:.3}s, stamp {:.3}s, solve {:.3}s, merit {:.3}s, postsolve {:.3}s, postloop {:.3}s, trunc {:.3}s, trap-trial {:.3}s, acceptance {:.3}s, tail {:.3}s, middle {:.3}s, other {:.3}s (wall {:.3}s)",
            total_step_attempts,
            total_quiet_steps,
            self.convergence_quality()
                .total_iterations
                .saturating_sub(newton_iterations_at_start),
            total_merit_trials,
            total_merit_retries,
            total_failed_attempts,
            failed_voltage_conv,
            failed_device_conv,
            failed_residual_only,
            total_top_nanos as f64 * 1e-9,
            total_setup_nanos as f64 * 1e-9,
            total_stamp_nanos as f64 * 1e-9,
            total_solve_nanos as f64 * 1e-9,
            total_merit_nanos as f64 * 1e-9,
            total_postsolve_nanos as f64 * 1e-9,
            total_postloop_nanos as f64 * 1e-9,
            total_trunc_nanos as f64 * 1e-9,
            total_trap_trial_nanos as f64 * 1e-9,
            total_acceptance_nanos as f64 * 1e-9,
            total_tail_nanos as f64 * 1e-9,
            total_middle_nanos as f64 * 1e-9,
            (transient_wall.as_nanos().saturating_sub(
                total_top_nanos
                    + total_setup_nanos
                    + total_stamp_nanos
                    + total_solve_nanos
                    + total_merit_nanos
                    + total_postsolve_nanos
                    + total_postloop_nanos
                    + total_trunc_nanos
                    + total_trap_trial_nanos
                    + total_acceptance_nanos
                    + total_tail_nanos
                    + total_middle_nanos
            )) as f64
                * 1e-9,
            transient_wall.as_secs_f64(),
        );
        log::debug!(
            "Transient postsolve detail: update {:.3}s, convergence {:.3}s, residual-proof {:.3}s",
            total_postsolve_update_nanos as f64 * 1e-9,
            total_postsolve_convergence_nanos as f64 * 1e-9,
            total_postsolve_residual_nanos as f64 * 1e-9,
        );
        if let Some(timings) = phase_timings {
            let linear = matrix.take_phase_times().unwrap_or_default();
            let seconds = |nanos: u128| {
                std::time::Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
            };
            let newton_iterations = self
                .convergence_quality()
                .total_iterations
                .saturating_sub(newton_iterations_at_start);
            timings.record(|record| {
                record.transient_runs += 1;
                record.transient_wall += transient_wall;
                record.transient_device_evaluation += seconds(total_device_evaluation_nanos);
                record.transient_matrix_assembly +=
                    seconds(total_stamp_nanos.saturating_sub(total_device_evaluation_nanos));
                record.transient_linear_solve += seconds(total_solve_nanos);
                record.transient_factor += linear.factor;
                record.transient_solve += linear.solve;
                record.transient_certificate += linear.certificate;
                record.transient_convergence_check +=
                    seconds(total_postsolve_update_nanos + total_postsolve_convergence_nanos);
                record.transient_residual_proof += seconds(total_postsolve_residual_nanos);
                record.transient_truncation += seconds(total_trunc_nanos);
                record.transient_output += seconds(total_output_nanos);
                record.transient_accepted_steps += accepted_interval_count as u64;
                record.transient_rejected_steps +=
                    total_step_attempts.saturating_sub(accepted_interval_count) as u64;
                record.transient_newton_iterations += newton_iterations as u64;
                record.transient_factorizations += linear.factorizations;
                record.transient_refactorizations += linear.refactorizations;
            });
        }

        if log::log_enabled!(log::Level::Debug)
            && let Some(node0_voltages) = result.voltages.first()
        {
            let v_min = node0_voltages.iter().copied().fold(f64::INFINITY, f64::min);
            let v_max = node0_voltages
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            log::debug!(
                "Stored voltages for node0: {} points, y_min={:.4}, y_max={:.4}",
                node0_voltages.len(),
                v_min,
                v_max
            );
        }

        if let Some(final_state) = &self.final_device_state
            && let Ok(mut final_state) = final_state.lock()
        {
            *final_state = Some(
                circuit
                    .transient_device_op_report(
                        &solution,
                        &diode_history.cqd_prev,
                        &bjt_history.accepted_terminal_currents,
                        Some(&bjt_history.accepted_external_bc_current),
                        Some([
                            &jfet_history.accepted_cqgs,
                            &jfet_history.accepted_cqgd,
                            &jfet_history.accepted_cqds,
                        ]),
                        Some(&mosfet_history.accepted_displacement_currents),
                    )
                    .map_err(SimulationError::Circuit)?,
            );
        }

        // The devices keep the tally; the circuit is local to this body, so the
        // count has to be lifted into the run's diagnostics before it is
        // dropped. Transient is the only phase in which bypass can fire.
        let bypassed = circuit.b3soi_bypass_hits();
        self.record_convergence(|quality| quality.bypassed_device_evaluations = bypassed);

        debug_assert_eq!(retry_count, 0);
        debug_assert_eq!(xyce_step_failure_count, 0);
        debug_assert_eq!(stale_accept_count, 0);
        debug_assert!(!circuit.xyce_core_trial_invalid());
        // A run its sink or its steady-state window stopped ends before the checkpoints still
        // scheduled.
        if scheduled_checkpoint_cursor != scheduled_checkpoint_times.len()
            && !rows.stopped()
            && !steady_ended
            && !abort
                .model_control()
                .is_some_and(|control| control.is_finished())
        {
            return Err(SimulationError::Circuit(format!(
                "transient ended at {t:.17e}s before scheduled checkpoint {:.17e}s was captured",
                scheduled_checkpoint_times[scheduled_checkpoint_cursor]
            )));
        }
        // The last accepted point ends its HDL time step before the final
        // checkpoint captures the design; see `end_mixed_digital_step`.
        #[cfg(feature = "veriloga")]
        circuit.end_mixed_digital_step(t)?;
        // A run a model ended with `$finish`, `$stop` or `$fatal` is complete
        // at the finish: nothing is left to resume, so it takes no checkpoint
        // after it, and the HDL host would refuse one.
        let design_finish = final_checkpoint_retention
            .is_retained()
            .then(|| abort.model_control().and_then(|control| control.finish()))
            .flatten();
        let final_checkpoint = if final_checkpoint_retention.is_retained()
            && design_finish.is_none()
        {
            if let Some(load) = &bsim4_load {
                load.record_linearizations(&circuit, &mut bsim4_history);
            }
            self.ensure_transport_history_copy(&bjt_history, retained_scheduled_transport_bytes)?;
            let final_runtime_resume_blockers =
                Self::exact_integration_runtime_resume_blockers(&circuit, accepted_interval_count);
            let final_accepted_junction_history =
                Self::capture_accepted_junction_transient_history_checkpoint(
                    &circuit,
                    crate::engine::transient::AcceptedJunctionHistories {
                        bjt_history: &bjt_history,
                        diode_history: &diode_history,
                        jfet_history: &jfet_history,
                        vbic_snapshot_cache: &vbic_snapshot_cache,
                        bsim3_history: &bsim3_history,
                        bsim4_history: &bsim4_history,
                        mosfet_history: &mosfet_history,
                    },
                )?;
            let final_accepted_junction_history =
                if final_accepted_junction_history.resume_blockers.is_empty() {
                    Self::normalize_accepted_junction_transient_history_checkpoint_for_order_one(
                        &circuit,
                        final_accepted_junction_history,
                        0.0,
                    )
                    .map_err(SimulationError::Circuit)?
                } else {
                    final_accepted_junction_history
                };
            let final_damped_status_checkpoint = xyce_damped_status
                .as_ref()
                .map(|status| status.capture_accepted_boundary_checkpoint())
                .transpose()
                .map_err(SimulationError::Circuit)?;
            let final_accepted_integration_runtime = AcceptedIntegrationRuntime::RestartNormalized(
                RestartNormalizedIntegrationRuntimeCheckpoint::capture(
                    t,
                    RestartNormalizedIntegrationRuntimeCapture {
                        lte_warmup_skips,
                        force_accept_cooldown,
                        livelock_streak,
                        livelock_last_restart_time: livelock_last_restart_t,
                        accepted_interval_count,
                        damped_first_solver_call: xyce_damped_first_solver_call,
                        damped_status: final_damped_status_checkpoint,
                        retry_count,
                        xyce_step_failure_count,
                        stale_accept_count,
                        resume_blockers: &final_runtime_resume_blockers,
                    },
                )
                .map_err(SimulationError::Circuit)?,
            );
            Some(
                TransientCheckpoint::capture_resumable(
                    checkpoint_netlist,
                    &self.config,
                    CheckpointIdentity {
                        fingerprint,
                        netlist_identity,
                        restart_identity,
                        simulation_identity,
                    },
                    CheckpointState {
                        time: t,
                        solution: &solution,
                        circuit: &circuit,
                        startup_mode,
                    },
                    CheckpointIntegrationState {
                        integration_max_step: Some(max_step),
                        integration_continuation: None,
                        pending_tline_arrivals: &pending_dynamic_tline_breakpoints,
                        edge_completions: &breakpoints.edge_completion_schedule(t),
                        requested_breakpoints: &breakpoints.model_request_schedule(t),
                        requested_landings: &breakpoints.model_landing_schedule(t),
                        floor_grid: veriloga_floor_grid,
                        event_restart: None,
                    },
                    AcceptedTransientRuntime {
                        accepted_solver_state: Some(
                            matrix
                                .capture_solver_checkpoint()
                                .map_err(|error| SimulationError::Circuit(error.to_string()))?,
                        ),
                        linearized_startup: initial_solution_mode
                            == startup::InitialSolutionMode::LinearizedSeed,
                        accepted_junction_history: final_accepted_junction_history,
                        accepted_integration_runtime: final_accepted_integration_runtime,
                    },
                    Some(&lte_estimator),
                )
                .map_err(SimulationError::Circuit)?
                .with_fft_history(fft_history)
                .with_published_row(
                    published_row_is_not_restart_state
                        .then(|| checkpoint::PublishedRow::last_of(rows.published(&result)))
                        .transpose()
                        .map_err(SimulationError::Circuit)?,
                ),
            )
        } else {
            None
        };
        #[cfg(feature = "veriloga")]
        {
            // The checkpoint above is the state still running at `t`; the
            // closing line ends this run's dump only.
            circuit.end_mixed_digital_run(t)?;
            // A run that captures its state serves another analysis, or is
            // one segment of a longer run, and neither is a whole transient.
            if state_capture.is_none() {
                crate::engine::held_findings::report_unknown_transient(&circuit);
            }
            circuit.mark_hdl_observed_traces(&mut result.digital_traces, &result.node_names);
            hdl_variables.mark_precision(&mut result, circuit.hdl_trace_precision());
            hdl_variables.record_sources(&mut result, &circuit);
        }
        if rows.keeps_rows() {
            // A steady-state window ends the run early, and its spectrum is the window's.
            let interrupted = state_capture.is_some()
                && t > 0.0
                && t < requested_stop
                && netlist
                    .fft_analyses
                    .iter()
                    .all(|card| card.stop.is_none_or(|stop| stop <= t));
            let fft_stop = if steady_ended || interrupted {
                t
            } else {
                requested_stop
            };
            result.fft_results =
                fft::evaluate_with_history(self, netlist, &result, fft_stop, fft_prefix, abort)?;
        }
        retained_result_values =
            Self::transient_result_value_count(&result).saturating_add(rows.unfilled_values());
        self.ensure_result_values(
            retained_result_values
                .saturating_add(
                    integral_trace.map_or(0, |trace| trace.borrow().retained_value_count()),
                )
                .saturating_add(retained_scheduled_checkpoint_values)
                .saturating_add(
                    final_checkpoint
                        .as_ref()
                        .map_or(0, TransientCheckpoint::retained_value_count),
                ),
        )?;
        let end = match (final_checkpoint, design_finish) {
            (Some(checkpoint), _) => Some(TransientEnd::Checkpoint(checkpoint)),
            (None, finish) => finish.map(TransientEnd::Finished),
        };
        if let Some(waves) = wave_outputs {
            result.wave_files = waves.into_inner().finish(requested_stop)?;
        }
        Ok((result, end, scheduled_checkpoints))
    }

    /// Run transient analysis with waveform compression for one explicitly
    /// selected startup contract.
    ///
    /// Uses multi-channel Ramer-Douglas-Peucker decimation. Every discarded
    /// sample is checked against the linearly interpolated retained waveform,
    /// using the configured absolute-plus-relative error bound.
    pub fn run_tran_compressed_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        compression: CompressionConfig,
        abort: &dyn AbortSignal,
    ) -> Result<TransientResultCompressed, SimulationError> {
        // Reuse the robust transient solver path, then apply waveform compression
        // during result marshaling. This keeps compressed and uncompressed physics
        // behavior identical, avoiding divergence between solver implementations.
        let result = self.run_tran_with_startup_mode_and_abort(
            netlist,
            tstop,
            max_step,
            startup_mode,
            abort,
        )?;

        self.compress_published_transient(netlist, &result, &compression, abort)
    }

    /// Run a checkpointed transient and independently compress its published
    /// analog result without altering the exact continuation state.
    ///
    /// The checkpoint is captured from the complete accepted solver state.
    /// Compression runs only after that capture and therefore cannot perturb
    /// the continuation trajectory or discard state required by resume.
    pub fn run_tran_checkpointed_compressed_with_startup_mode_and_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        max_step: Value,
        startup_mode: TransientStartupMode,
        compression: CompressionConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResultCompressed, TransientEnd), SimulationError> {
        let (result, end) = self.run_tran_checkpointed_with_startup_mode_and_abort(
            netlist,
            tstop,
            max_step,
            startup_mode,
            abort,
        )?;
        let compressed =
            self.compress_published_transient(netlist, &result, &compression, abort)?;
        Ok((compressed, end))
    }

    /// Resume from an exact checkpoint while independently compressing the
    /// returned segment's analog result.
    pub fn run_tran_resume_compressed_with_abort(
        &self,
        netlist: &Netlist,
        checkpoint: &TransientCheckpoint,
        tstop: Value,
        max_step: Value,
        compression: CompressionConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResultCompressed, TransientEnd), SimulationError> {
        let (result, end) =
            self.run_tran_resume_with_abort(netlist, checkpoint, tstop, max_step, abort)?;
        let compressed =
            self.compress_published_transient(netlist, &result, &compression, abort)?;
        Ok((compressed, end))
    }
}

fn validate_transient_window(tstop: Value, max_step: Value) -> Result<(), SimulationError> {
    if !tstop.is_finite() || tstop <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Transient stop time must be a positive finite number of seconds, got {tstop}"
        )));
    }
    if !max_step.is_finite() || max_step <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Transient max_step must be a positive finite number of seconds, got {max_step}"
        )));
    }
    Ok(())
}

#[cfg(all(test, feature = "veriloga"))]
mod hdl_run_ahead_tests;

#[cfg(test)]
mod physical_dispatch_tests;

#[cfg(test)]
mod tests {
    use super::step_control::SourceActivityDeltas;
    use super::*;
    use crate::engine::waveform::TransientCompressionSignal;
    use crate::{Netlist, SimulationConfig};
    use std::cell::Cell;

    /// A diverging trial iterate whose assembled system overflows is a
    /// rejected iterate, as a non-finite device evaluation is; a singular
    /// system or a structural stamping failure still ends the run.
    #[test]
    fn an_overflowing_trial_system_is_a_rejectable_iterate() {
        let overflow = SimulationError::from(crate::solver::SolverError::Overflow);
        assert_eq!(
            rejectable_trial_detail(&overflow).as_deref(),
            Some(overflow.to_string().as_str())
        );
        let trial = SimulationError::from(crate::device::StampError::nonfinite_trial(
            "d1",
            "diode 'd1' current overflowed",
        ));
        assert_eq!(
            rejectable_trial_detail(&trial).as_deref(),
            Some("diode 'd1' current overflowed")
        );
        for fatal in [
            SimulationError::from(crate::solver::SolverError::SingularMatrix),
            SimulationError::Circuit("no such branch".to_string()),
        ] {
            assert_eq!(rejectable_trial_detail(&fatal), None, "{fatal}");
        }
        assert!(matches!(
            rescued_or_rejected_nonfinite(Err(overflow)),
            Ok(None)
        ));
    }

    /// The direct Xyce DAE path judges a diverging trial as the matrix path
    /// does: Q, F or B loads that leave the finite range reject the trial
    /// like an overflowing assembled system, and a non-finite residual has
    /// the infinite norms `raw_residual_norms` gives it, which no status test
    /// accepts. A non-finite accepted history or a malformed vector is the
    /// circuit's and still ends the run.
    #[test]
    fn a_direct_dae_trial_that_leaves_the_finite_range_is_rejectable() {
        let mut workspace = XyceOneStepWorkspace::new(2);
        let correction = |workspace: &mut XyceOneStepWorkspace,
                          vectors: &crate::circuit::dae::XyceDaeVectors,
                          previous_q: &[Value]| {
            workspace
                .form_correction_rhs(vectors, previous_q, None, 1.0e-9, XyceOneStepOrder::First)
                .map(<[Value]>::to_vec)
                .map_err(direct_dae_correction_error)
        };
        for load in 0..3 {
            let mut vectors = crate::circuit::dae::XyceDaeVectors::new(2);
            let (q, f, b) = vectors.q_f_b_mut();
            [q, f, b][load][1] = Value::INFINITY;
            let error = correction(&mut workspace, &vectors, &[0.0, 0.0]).unwrap_err();
            assert!(
                rejectable_trial_detail(&error).is_some(),
                "load {load}: {error}"
            );
        }
        // Finite loads whose correction overflows are the trial's too.
        let mut vectors = crate::circuit::dae::XyceDaeVectors::new(2);
        vectors.q_f_b_mut().0[0] = Value::MAX;
        let error = correction(&mut workspace, &vectors, &[0.0, 0.0]).unwrap_err();
        assert!(rejectable_trial_detail(&error).is_some(), "{error}");

        let finite = crate::circuit::dae::XyceDaeVectors::new(2);
        for history in [&[0.0, Value::NAN][..], &[0.0][..]] {
            let error = correction(&mut workspace, &finite, history).unwrap_err();
            assert_eq!(rejectable_trial_detail(&error), None, "{error}");
        }
        assert_eq!(
            correction(&mut workspace, &finite, &[0.0, 0.0]).unwrap(),
            [0.0, 0.0]
        );

        assert_eq!(
            direct_xyce_dae_norms(&[1.0, Value::NAN]),
            (Value::INFINITY, Value::INFINITY)
        );
        assert_eq!(direct_xyce_dae_norms(&[3.0, -4.0]), (4.0, 5.0));
    }

    /// A step that ran out of retries is a convergence failure even when an
    /// earlier, larger attempt at the same timepoint rejected a non-finite
    /// trial: the trial is context on that failure, so every frontend still
    /// reads the convergence category (the CLI's exit 82) and the count.
    #[test]
    fn an_exhausted_step_keeps_its_convergence_category_with_a_carried_trial() {
        let carried = Some(("B1: exp overflow".to_string(), 1.0e-9, 2.5e-12));
        for nonconvergence in [
            SimulationError::ConvergenceFailed(17),
            SimulationError::MixedConvergenceFailed {
                iterations: 17,
                context: "after the edge on `d`".to_string(),
            },
        ] {
            let error = exhausted_step_failure(nonconvergence, false, carried.clone());
            let descriptor = error.descriptor();
            assert_eq!(
                descriptor.category,
                crate::SimulationErrorCategory::Convergence,
                "{error}"
            );
            assert_eq!(descriptor.iterations, Some(17), "{error}");
            let text = error.to_string();
            assert!(
                text.contains("an earlier attempt at this timepoint (t=1.000000e-9, dt=2.500e-12)")
                    && text.contains("rejected a non-finite device trial: B1: exp overflow"),
                "{text}"
            );
        }
        // The attempt that itself rejected the trial still reports the trial.
        let own = exhausted_step_failure(SimulationError::ConvergenceFailed(17), true, carried);
        assert!(
            own.to_string()
                .contains("Transient recovery exhausted at t=1.000000e-9"),
            "{own}"
        );
    }

    /// Compress one hand-built accepted result with no authored interval
    /// schedule, no post-results, and no parent identity.
    fn compress_for_test(
        result: &TransientResult,
        config: &CompressionConfig,
        mandatory_time_points: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<TransientResultCompressed, SimulationError> {
        let schedule = TransientCompressionOutputSchedule {
            output_time_points: mandatory_time_points,
            interval_schedule: None,
            start_time: result.time.first().copied().unwrap_or(0.0),
            stop_time: result.time.last().copied().unwrap_or(0.0),
            max_points: usize::MAX,
        };
        compress_transient_result(
            result,
            config,
            &schedule,
            TransientPostResults::default(),
            TransientResultIdentity::default(),
            abort,
        )
    }

    #[test]
    fn canonical_final_step_time_repairs_subtraction_addition_round_trip() {
        const CURRENT_TIME: Value = Value::from_bits(0x3e02_db21_7f74_4098);
        const STOP_TIME: Value = Value::from_bits(0x3e42_ffcc_ca47_13bf);

        let remaining = STOP_TIME - CURRENT_TIME;
        assert_ne!(
            (CURRENT_TIME + remaining).to_bits(),
            STOP_TIME.to_bits(),
            "the oracle pair must retain its one-ULP subtraction/addition mismatch"
        );
        assert_eq!(
            canonical_transient_step_time(CURRENT_TIME, remaining, STOP_TIME).to_bits(),
            STOP_TIME.to_bits(),
            "a step that consumes the remaining interval must use the exact requested horizon"
        );
    }

    #[test]
    fn exact_veriloga_event_time_survives_subtraction_addition_round_trip() {
        const CURRENT_TIME: Value = Value::from_bits(0x3e02_db21_7f74_4098);
        const EVENT_TIME: Value = Value::from_bits(0x3e42_ffcc_ca47_13bf);
        let dt = EVENT_TIME - CURRENT_TIME;
        let stop_time = EVENT_TIME * 2.0;

        assert_ne!(
            canonical_transient_step_time(CURRENT_TIME, dt, stop_time).to_bits(),
            EVENT_TIME.to_bits(),
            "the oracle must miss the interior event by one ULP without its absolute target"
        );
        assert_eq!(
            canonical_transient_step_time_with_device_event(
                CURRENT_TIME,
                dt,
                stop_time,
                Some(EVENT_TIME),
            )
            .to_bits(),
            EVENT_TIME.to_bits()
        );
        assert!(accepted_step_hits_breakpoint(true, false, false));
    }

    #[test]
    fn veriloga_events_below_the_hard_minimum_land_on_the_earliest_reachable_time() {
        const NO_HORIZON: Value = Value::INFINITY;
        let grid = &mut FloorLandingGrid::default();
        assert_eq!(
            landed_veriloga_event_time(grid, 1.25, 1.0, 0.25, NO_HORIZON)
                .expect("an event exactly at the hard minimum is schedulable"),
            1.25,
            "an event the solver can reach keeps its own exact time"
        );

        let landed =
            landed_veriloga_event_time(grid, 1.25, 1.0, 0.250_000_000_000_000_1, NO_HORIZON)
                .expect("an event below the hard minimum lands rather than ending the run");
        assert!(
            landed >= 1.25,
            "the landing may not precede the event it stands in for, saw {landed}"
        );
        assert!(
            (landed - 1.0 - 0.250_000_000_000_000_1).abs() <= 4.0 * (landed.next_up() - landed),
            "the landed time must be one floor from the accepted time, saw {landed}"
        );

        // The clock scale this actually arises at: a femtosecond of digital
        // time after a hundred microseconds of analog time, against ngspice's
        // ten-femtosecond floor for a millisecond maximum step.
        let accepted = 1.005e-4;
        let landed =
            landed_veriloga_event_time(grid, accepted + 1.0e-15, accepted, 1.0e-14, NO_HORIZON)
                .expect("a femtosecond follow-up lands");
        assert!(
            (landed - accepted - 1.0e-14).abs() <= 4.0 * (landed.next_up() - landed),
            "the landed time must be one floor from the accepted time, saw {:e}",
            landed - accepted
        );

        // A landing that would leave a sliver before the horizon lands on it:
        // the interval it would leave behind is one the solver cannot take.
        let horizon = accepted + 1.5e-14;
        assert_eq!(
            landed_veriloga_event_time(
                &mut FloorLandingGrid::default(),
                accepted + 1.0e-15,
                accepted,
                1.0e-14,
                horizon,
            )
            .expect("a femtosecond follow-up lands"),
            horizon,
            "a landing half a floor short of the horizon is the horizon"
        );

        // So is an event far enough ahead to take as is: `.tran 1n 100n`
        // parses its stop time one ulp above the double a 10 ns clock's tenth
        // tick converts to, and the sliver between them is no interval at all.
        let stop: Value = 100.0 * 1.0e-9;
        let tick: Value = 1.0e-7;
        assert_eq!(stop, tick.next_up());
        assert_eq!(
            landed_veriloga_event_time(&mut FloorLandingGrid::default(), tick, 9.0e-8, 1e-20, stop)
                .expect("the stop-time tick lands"),
            stop,
            "an event one ulp short of the horizon is the horizon"
        );
        assert_eq!(
            landed_veriloga_event_time(&mut FloorLandingGrid::default(), tick, 9.0e-8, 1e-20, 2e-7)
                .expect("an interior tick lands"),
            tick,
            "an event clear of the horizon keeps its own exact time"
        );

        let error = landed_veriloga_event_time(grid, 1.25, 1.0, Value::NAN, NO_HORIZON)
            .expect_err("an unusable hard minimum has no instant to land on");
        assert!(error.to_string().contains("invalid solver hard minimum"));
    }

    /// C6 under `.tran 50n 0.8m 0 2n`: its 25600th 31.25 ns tick converts to
    /// `7.999999999999999e-4`, one ulp below the `0.8m` stop time, and the
    /// floor fixed when the run started, `1e-11` of the 2 ns maximum step, is
    /// a fifth of that ulp. At that floor the tick is a landing of its own,
    /// and the one-ulp sliver after it is a step the clock cannot take: the
    /// run was refused there, 4e5 maximum steps in. At the floor the stepper
    /// holds at the accepted clock, the tick is the stop time, and a run
    /// already on the tick reaches the stop time in one step.
    #[test]
    fn a_tick_one_ulp_before_the_stop_time_is_the_stop_time_at_the_clocks_floor() {
        let stop: Value = 0.8 * 1.0e-3;
        let tick: Value = 8.0e8 * 1.0e-12;
        assert_eq!(tick.next_up(), stop, "the C6 pair");
        let max_step = 2.0e-9;
        let accepted = tick - max_step;
        let dialect_floor = Engine::ngspice_hard_min_timestep(max_step, 1.0e-15);
        assert!(dialect_floor < 0.5 * (stop - tick), "the case under test");

        let started = hard_min_at_clock(dialect_floor, 0.0, 0.0);
        assert_eq!(started, dialect_floor, "the startup floor is the dialect's");
        assert_eq!(
            landed_veriloga_event_time(
                &mut FloorLandingGrid::default(),
                tick,
                accepted,
                started,
                stop
            )
            .expect("the tick lands"),
            tick,
            "the startup floor keeps the tick apart from the stop time"
        );
        let error =
            breakpoints::fit_model_interval(tick, stop, started, started, max_step, max_step, true)
                .expect_err("a floor step cannot advance the clock off the tick");
        assert!(
            error
                .to_string()
                .contains("cannot integrate to mandatory time"),
            "{error}"
        );

        let floor = hard_min_at_clock(dialect_floor, 0.0, accepted);
        assert_eq!(floor, crate::numerics::integration::clock_resolution(stop));
        assert_eq!(
            landed_veriloga_event_time(
                &mut FloorLandingGrid::default(),
                tick,
                accepted,
                floor,
                stop
            )
            .expect("the tick lands"),
            stop,
            "the floor at the accepted clock lands the tick on the stop time"
        );
        let step =
            breakpoints::fit_model_interval(tick, stop, floor, floor, max_step, max_step, true)
                .expect("a run on the tick fits the step to the stop time");
        assert!(
            tick + step >= stop,
            "the step reaches the stop time: {step:e}"
        );
    }

    /// A coupled code-model event computed one or two ulps past the stop time
    /// is keyed on the tick image it is a rounding from, at or before the
    /// stop time, and is then delivered there: less than one floor apart is
    /// one instant, whichever side of the horizon the rounding fell. An
    /// uncoupled queue keys the sum itself, past the horizon, where no step
    /// lands. Both spellings of a 100 ns stop time are covered: the double
    /// nearest 100 ns, which is the tick's own image, and `100 * 1e-9`, one ulp
    /// above it.
    #[cfg(feature = "veriloga")]
    #[test]
    fn a_coupled_event_a_rounding_past_the_stop_time_is_delivered_at_it() {
        use crate::xspice::event_scheduler::{EventLattice, TimeResolution};
        use crate::xspice::{DigitalValue, XspiceEventScheduler};
        let resolution = TimeResolution::new(-12).expect("1 ps");
        let image = resolution.ticks_to_seconds(100_000).expect("100 ns");
        for stop in [image, 100.0 * 1.0e-9] {
            let max_step = 1.0e-9;
            let accepted = 99.0e-9;
            let floor = hard_min_at_clock(
                Engine::ngspice_hard_min_timestep(max_step, 1.0e-15),
                0.0,
                accepted,
            );
            for ulps in 1..=2 {
                let mut sum = stop;
                for _ in 0..ulps {
                    sum = sum.next_up();
                }
                // A crossing at the accepted point and the delay that puts
                // its output `ulps` past the stop time: the subtraction is
                // exact, so the code model's sum is that instant.
                let delay = sum - accepted;
                assert_eq!(accepted + delay, sum);

                let mut uncoupled = XspiceEventScheduler::new();
                uncoupled.schedule_delayed(accepted, delay, 1, "y", "abuf", DigitalValue::one());
                assert_eq!(uncoupled.next_event_time(), Some(sum));
                assert!(sum > stop, "an uncoupled sum stays past the horizon");

                let mut coupled = XspiceEventScheduler::new();
                coupled.set_lattice(Some(EventLattice::new(resolution, floor)));
                coupled.schedule_delayed(accepted, delay, 1, "y", "abuf", DigitalValue::one());
                let key = coupled.next_event_time().expect("the output is queued");
                assert_eq!(key.to_bits(), image.to_bits(), "{ulps} ulps past {stop:e}");
                assert!(key <= stop);
                assert_eq!(
                    landed_veriloga_event_time(
                        &mut FloorLandingGrid::default(),
                        key,
                        accepted,
                        floor,
                        stop
                    )
                    .expect("the event lands"),
                    stop,
                    "the coupled event is delivered at the stop time"
                );
            }
        }
    }

    /// BUG 662's pulse corner at 25.1 ns and its line arrival, the corner
    /// launched at 5.1 ns and carried through two 10 ns delays, are one instant
    /// one ulp apart (2.51e-8 against 2.5100000000000003e-8, under a Xyce
    /// floor of 5.6e-23 s): the landing is the later clock, and serves both. A
    /// clock clear of the accepted point and of the next is its own landing,
    /// one less than a floor after the accepted point lands one floor after
    /// it, and one less than a floor before the stop time is the stop.
    #[test]
    fn coincident_physical_clocks_land_on_the_later_one() {
        const NO_HORIZON: Value = Value::INFINITY;
        let corner: Value = 25.0e-9 + 0.1e-9;
        let arrival = corner.next_up();
        assert_eq!(arrival, 2.5100000000000003e-8, "the BUG 662 pair");
        let floor = 5.6e-23;
        let schedule = [corner, arrival, 30.1e-9];
        let next_after = |after: Value| Ok(schedule.iter().copied().find(|time| *time > after));
        let land = |earliest, accepted, floor, stop| {
            let mut grid = FloorLandingGrid::default();
            let landing =
                physical_event_landing(earliest, accepted, &mut grid, floor, stop, next_after)
                    .unwrap();
            assert_eq!(landing.from, earliest, "the run starts at its first clock");
            landing.time
        };

        assert_eq!(
            land(corner, 0.0, floor, NO_HORIZON),
            arrival,
            "the corner lands with the arrival one ulp after it"
        );
        assert_eq!(
            land(arrival, 0.0, floor, NO_HORIZON),
            arrival,
            "a clock five nanoseconds on is its own landing"
        );
        assert_eq!(
            land(corner, 0.0, 0.0, NO_HORIZON),
            corner,
            "no floor, no coincidence"
        );
        // The clocks are 3.3e-24 s apart here, so one floor on is a clock of
        // its own past both of them.
        let accepted = corner.next_down();
        assert_eq!(
            land(corner, accepted, floor, NO_HORIZON),
            accepted + floor,
            "no interval reaches a clock less than one floor away"
        );
        assert!(accepted + floor > arrival);
        let stop = arrival.next_up();
        assert_eq!(
            land(corner, 0.0, floor, stop),
            stop,
            "the landing one ulp before the stop time is the stop time"
        );
    }

    /// Ten thousand consecutive floor landings leave a round `tstop` reachable.
    ///
    /// The schedule here is the one the landing contract exists for: a module
    /// asking for another activation a femtosecond after every point the solver
    /// lands on, under ngspice's ten-femtosecond floor for a millisecond
    /// maximum step. Ten thousand of those cross a decade, which is exactly the
    /// distance from the origin to `tstop` in this fixture.
    ///
    /// Both rules are marched side by side. Chaining each landing onto the
    /// previous one — `accepted + hard_min` nudged up until the difference
    /// measures a floor — rounds upwards once per point, and that shows up at
    /// both ends of the run: the *third* landing already sits a couple of ulps
    /// beyond one floor, which a bound pinned at the floor has no step to
    /// reach, and after ten thousand the drift has put the last interval to
    /// `tstop` under the floor. Both end the run at `fit_model_interval` over
    /// an interval that looks exactly like the floor it is said not to satisfy.
    /// The grid rule derives every landing from the origin instead, so the
    /// residual is zero by construction and both intervals fit.
    #[test]
    fn a_long_run_of_floor_landings_leaves_a_round_stop_time_reachable() {
        const HARD_MIN: Value = 1.0e-14;
        const TMAX: Value = 1.0e-3;
        const TSTOP: Value = 1.0e-10;
        const LANDINGS: usize = 9_999;
        const NO_HORIZON: Value = Value::INFINITY;

        // The rule the grid replaces, kept here because it is the reproduction:
        // `accepted + hard_min`, nudged up until the difference measures at
        // least one floor.
        let chain = |accepted: Value| {
            let mut landed = accepted + HARD_MIN;
            for _ in 0..4 {
                if landed - accepted >= HARD_MIN {
                    break;
                }
                landed = landed.next_up();
            }
            landed
        };
        // What the stop-time rule absorbs: the accumulated addition error it
        // already forgives a canonical horizon.
        let roundoff = 64.0 * Value::EPSILON * TSTOP;
        let fit_stop = |from: Value| {
            super::breakpoints::fit_model_interval(
                from, TSTOP, HARD_MIN, HARD_MIN, TMAX, TMAX, true,
            )
        };
        // The same fit for a scheduled event, against a model bound that is the
        // floor itself.
        let fit_event = |from: Value, to: Value| {
            super::breakpoints::fit_model_interval(
                from, to, HARD_MIN, HARD_MIN, TMAX, HARD_MIN, false,
            )
        };

        let grid = &mut FloorLandingGrid::default();
        let mut on_grid = 0.0;
        let mut chained = 0.0;
        let mut third = (0.0, 0.0, 0.0);
        for landing in 1..=LANDINGS {
            let (previous_grid, previous_chain) = (on_grid, chained);
            // Every point's schedule asks for a target no analog instant
            // separates from it.
            on_grid =
                landed_veriloga_event_time(grid, on_grid + 1.0e-15, on_grid, HARD_MIN, NO_HORIZON)
                    .expect("a sub-minimum target lands");
            chained = chain(chained);
            if landing == 3 {
                third = (previous_grid, on_grid, previous_chain);
            }
            if landing % 1_000 == 0 {
                let ideal = landing as Value * HARD_MIN;
                let ulp = ideal.next_up() - ideal;
                println!(
                    "after {landing:5} floor landings: on the grid t={on_grid:.17e}s \
                     (residual {:+.3e}s = {:+.1} ulps), chained t={chained:.17e}s \
                     (residual {:+.3e}s = {:+.1} ulps)",
                    on_grid - ideal,
                    (on_grid - ideal) / ulp,
                    chained - ideal,
                    (chained - ideal) / ulp,
                );
            }
        }

        // The near end of the reproduction: the third landing. The nudge puts it
        // strictly beyond one floor, which is the interval a bound pinned at the
        // floor has no step to reach, and it is why a re-arming femtosecond
        // timer used to be refused three points into the analysis.
        let (third_from, third_grid, third_chain_from) = third;
        let third_chain = chain(third_chain_from);
        println!(
            "third landing from t={third_chain_from:.17e}s: nudged to {third_chain:.17e}s \
             (interval {:.17e}s), on the grid {third_grid:.17e}s (interval {:.17e}s)",
            third_chain - third_chain_from,
            third_grid - third_from
        );
        assert!(
            third_chain - third_chain_from > HARD_MIN,
            "the nudge must land beyond one floor, which is what the bound cannot reach"
        );
        for (from, to, what) in [
            (third_from, third_grid, "the grid landing"),
            (third_chain_from, third_chain, "the nudged landing"),
        ] {
            let dt = fit_event(from, to)
                .unwrap_or_else(|error| panic!("{what} must be one step from its point: {error}"));
            assert!(
                (dt - HARD_MIN).abs() <= HARD_MIN * 1.0e-9,
                "{what} is one floor away, saw {dt:.17e}s"
            );
        }
        // The tolerance is the grid's own rounding and nothing wider: an
        // interval the bound genuinely cannot take still refuses.
        assert!(
            fit_event(third_from, third_from + 1.5 * HARD_MIN).is_err(),
            "an interval half a floor past the bound is not a rounding of it"
        );

        // The far end: the drift is what puts the last interval under the floor.
        let ideal = LANDINGS as Value * HARD_MIN;
        let ulp = ideal.next_up() - ideal;
        assert!(
            chained - ideal > roundoff,
            "chaining each landing onto the last must drift past what the stop-time rule \
             forgives ({roundoff:.3e}s), saw {:+.3e}s ({:+.1} ulps)",
            chained - ideal,
            (chained - ideal) / ulp
        );
        let refusal = fit_stop(chained)
            .expect_err("the drifted march must leave the stop time unreachable")
            .to_string();
        println!("chained march at the stop time: {refusal}");
        assert!(
            refusal.contains("cannot integrate to mandatory time")
                && refusal.contains("cannot satisfy model minimum"),
            "the drift must surface as the unreachable-mandatory-time refusal, saw {refusal}"
        );

        // The grid is the fix: every landing is `origin + k * hard_min` from
        // the one origin, so there is no residual to accumulate at all.
        assert_eq!(
            on_grid, ideal,
            "a landing must be the k-th point of the grid its run started on"
        );
        let dt = fit_stop(on_grid).expect("the stop time stays reachable from the grid");
        assert!(
            (dt - HARD_MIN).abs() <= HARD_MIN * 1.0e-9,
            "the last interval is the floor itself, saw {dt:.17e}s"
        );

        // The re-landing after a moved floor, and the refinement path, both ask
        // twice about one accepted point. Asking again may not advance the run.
        let again =
            landed_veriloga_event_time(grid, on_grid + 1.0e-15, on_grid, HARD_MIN, NO_HORIZON)
                .expect("a sub-minimum target lands");
        let repeated = landed_veriloga_event_time(grid, again, on_grid, HARD_MIN, NO_HORIZON)
            .expect("re-landing an already landed target is the same question");
        assert_eq!(
            again, repeated,
            "one accepted point has one landing, however many callers ask for it"
        );
    }

    /// The sub-minimum activation count is a run of *consecutive* points, and
    /// one resolvable interval ends it however long the run was.
    ///
    /// The floor test is what decides "resolvable" — applied to the *realized
    /// advance* of the point, which is what says whether the run moved — and it
    /// has to read an interval one ulp either side of the floor the way the
    /// landing contract writes one: `landed_veriloga_event_time` nudges up, a
    /// snapped breakpoint rounds either way, and a point genuinely making
    /// progress is orders of magnitude clear of both.
    #[test]
    fn one_resolvable_interval_ends_the_sub_minimum_activation_run() {
        assert_eq!(sub_minimum_activation_streak_after(0, true), 1);
        assert_eq!(
            sub_minimum_activation_streak_after(SUB_MINIMUM_ACTIVATION_REPORT - 1, true),
            SUB_MINIMUM_ACTIVATION_REPORT
        );
        assert_eq!(
            sub_minimum_activation_streak_after(SUB_MINIMUM_ACTIVATION_REFUSE - 1, true),
            SUB_MINIMUM_ACTIVATION_REFUSE
        );
        assert_eq!(
            sub_minimum_activation_streak_after(SUB_MINIMUM_ACTIVATION_REFUSE - 1, false),
            0,
            "a resolvable interval one point short of the refusal starts the count again"
        );
        assert_eq!(
            sub_minimum_activation_streak_after(usize::MAX, true),
            usize::MAX
        );

        assert!(interval_is_within_solver_floor(1.0e-14, 1.0e-14));
        assert!(interval_is_within_solver_floor(1.0e-15, 1.0e-14));
        assert!(
            interval_is_within_solver_floor(1.0e-14_f64.next_up(), 1.0e-14),
            "a landing nudged up by an ulp is still the floor"
        );
        assert!(
            !interval_is_within_solver_floor(1.1e-14, 1.0e-14),
            "eleven femtoseconds against a ten-femtosecond floor is an interval the solver can take"
        );
        assert!(!interval_is_within_solver_floor(Value::NAN, 1.0e-14));
        assert!(!interval_is_within_solver_floor(1.0e-15, 0.0));
    }

    /// The seam between the two guards: a cadence the solver *can* resolve, on
    /// a point that did not advance past the floor.
    ///
    /// The floor-dt livelock detector stands aside for any point a schedule
    /// paced — its premise is that the controller's own truncation feedback
    /// chose the width — so that population has to be counted here or by
    /// nothing. It used to be counted only when the *schedule* was at or under
    /// the floor, which left every cadence in `(delmin, 64 * delmin]` outside
    /// both bounds while the analysis advanced one minimum step per point.
    #[test]
    fn a_sub_minimum_activation_point_is_one_a_schedule_paced_and_the_clock_did_not_leave() {
        const FLOOR: Value = 1.0e-14;
        const CEILING: Value = FLOOR * 64.0;

        let seam = accepted_point_schedule_of(2.0e-13, FLOOR, FLOOR, CEILING);
        assert!(seam.paced, "a 200 fs cadence is inside the 640 fs ceiling");
        assert!(
            seam.held_at_floor,
            "a paced point that advanced by one minimum step is counted, however coarse \
             the schedule is"
        );
        assert!(
            !seam.schedule_within_floor,
            "the schedule itself is twenty minimum steps wide, which is what decides the \
             wording rather than the count"
        );

        let advancing = accepted_point_schedule_of(2.0e-13, 2.0e-14, FLOOR, CEILING);
        assert!(advancing.paced);
        assert!(
            !advancing.held_at_floor,
            "two minimum steps of progress ends the run, whatever is queued next"
        );

        let free = accepted_point_schedule_of(1.0e-12, FLOOR, FLOOR, CEILING);
        assert!(
            !free.paced && !free.held_at_floor,
            "a picosecond away is outside the detector's ceiling, so that detector is the \
             one that owns the point"
        );

        let below = accepted_point_schedule_of(1.0e-15, 1.0e-15, FLOOR, CEILING);
        assert!(
            below.paced && below.held_at_floor && below.schedule_within_floor,
            "a femtosecond cadence is the case this bound was written for"
        );

        let unscheduled = accepted_point_schedule_of(Value::INFINITY, FLOOR, FLOOR, CEILING);
        assert!(
            !unscheduled.paced && !unscheduled.held_at_floor,
            "no queued activation is not a paced point"
        );
    }

    #[test]
    fn refined_device_root_restarts_history_without_a_scheduled_breakpoint() {
        let hit_breakpoint = accepted_step_hits_breakpoint(true, false, false);

        assert!(hit_breakpoint);
        assert_eq!(
            Engine::next_trapezoidal_order_after_accepted_step(2, hit_breakpoint, true),
            1
        );
        assert!(!accepted_step_hits_breakpoint(false, false, false));
    }

    fn run_native_bjt_total_leads(
        method: &str,
        pnp: bool,
        dynamic_charge: bool,
    ) -> TransientResult {
        let (kind, collector_bias, base_waveform) = if pnp {
            ("PNP", "-5", "PULSE(0 -1 1n 0.25n 0.25n 2n 5n)")
        } else {
            ("NPN", "5", "PULSE(0 1 1n 0.25n 0.25n 2n 5n)")
        };
        let base_waveform = if dynamic_charge {
            base_waveform
        } else if pnp {
            "-0.75"
        } else {
            "0.75"
        };
        let charge = if dynamic_charge { "1u" } else { "0" };
        let source = format!(
            "Native BJT accepted total lead currents\n\
             VE 0 E 0\n\
             VC 0 C {collector_bias}\n\
             VB 0 B {base_waveform}\n\
             VS 0 S 0\n\
             Q1 C B E S QMOD\n\
             .MODEL QMOD {kind} LEVEL=1 IS=3e-14 BF=130 BR=1 \
             RB=45 RBM=45 RC=2 RE=1 CJE={charge} CJC={charge} CJS={charge} \
             TF=0 TR=0 VJE=0.75 VJC=0.75\n\
             .OPTIONS TIMEINT METHOD={method}\n\
             .TRAN 0.5n 8n\n\
             .PRINT TRAN I(VB) I(VC) I(VE) I(VS) \
             IC(Q1) IB(Q1) IE(Q1) IS(Q1)\n\
             .END\n"
        );
        let netlist = Netlist::parse_with_options(
            &source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("native BJT lead-current deck parses");
        Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
            .run_tran(&netlist, 8.0e-9, 0.5e-9)
            .unwrap_or_else(|error| panic!("native BJT lead-current transient failed: {error}"))
    }

    fn assert_native_bjt_total_lead_kcl(result: &TransientResult, expect_dynamic: bool) {
        assert!(result.time.len() >= 2);
        assert!(result.time.windows(2).all(|pair| pair[1] > pair[0]));
        let terminal_pairs = [("VB", "IB"), ("VC", "IC"), ("VE", "IE"), ("VS", "IS")];
        let mut leads = Vec::new();
        for (source, parameter) in terminal_pairs {
            let source_current = result
                .try_branch_current_waveform_named(source)
                .unwrap_or_else(|| panic!("missing {source} branch trace"));
            let lead = result
                .try_device_op_waveform_named("q1", &parameter.to_ascii_lowercase())
                .unwrap_or_else(|| panic!("missing Q1 {parameter} trace"));
            assert_eq!(source_current.len(), result.time.len());
            assert_eq!(lead.len(), result.time.len());
            assert!(source_current.iter().all(|value| value.is_finite()));
            assert!(lead.iter().all(|value| value.is_finite()));
            for (index, (&source_value, &lead_value)) in
                source_current.iter().zip(lead.iter()).enumerate()
            {
                assert!(
                    (source_value - lead_value).abs() <= 1.0e-6,
                    "{parameter} authored-lead KCL changed at row {index}: source={source_value:e}, lead={lead_value:e}"
                );
            }
            leads.push(lead);
        }
        for index in 0..result.time.len() {
            let terminal_sum = leads.iter().map(|lead| lead[index]).sum::<Value>();
            assert!(
                terminal_sum.abs() <= 1.0e-6,
                "four-terminal BJT KCL changed at row {index}: sum={terminal_sum:e}"
            );
        }
        if expect_dynamic {
            assert!(
                leads.iter().any(|lead| {
                    lead.iter()
                        .skip(1)
                        .any(|value| (value - lead[0]).abs() > 1.0e-4)
                }),
                "large junction charges must create a non-static accepted lead waveform"
            );
        } else {
            for lead in leads {
                assert!(
                    lead.iter().all(|value| (value - lead[0]).abs() <= 1.0e-10),
                    "zero-charge constant-bias lead waveform changed: {lead:?}"
                );
            }
        }
    }

    #[test]
    fn native_bjt_total_leads_follow_trap_and_gear_companions_with_external_series() {
        for (method, pnp) in [("7", false), ("8", false), ("8", true)] {
            let result = run_native_bjt_total_leads(method, pnp, true);
            assert_native_bjt_total_lead_kcl(&result, true);
        }
    }

    #[test]
    fn native_bjt_zero_charge_leads_keep_static_t0_and_accepted_values() {
        let result = run_native_bjt_total_leads("7", false, false);
        assert_native_bjt_total_lead_kcl(&result, false);
    }

    #[test]
    fn v20_junction_history_lifecycle_preserves_origin_restart_and_seam_reports() {
        let source = "\
v20 accepted junction history lifecycle
VC 0 C 0
VB 0 B 0
VD 0 D 0
Q1 C B 0 QMOD
D1 D 0 DMOD
.MODEL QMOD NPN LEVEL=1 IS=3e-14 BF=130 CJE=0 CJC=0 TF=0 TR=0
.MODEL DMOD D IS=1e-14 CJO=0 TT=0
.TRAN 1n 2n
.PRINT TRAN IC(Q1)
.END
";
        let netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("v20 junction lifecycle deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));

        let (_, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                1.0e-9,
                1.0e-9,
                TransientStartupMode::OperatingPoint,
                &[0.0],
                &crate::NoAbort,
            )
            .expect("t=0 scheduled junction checkpoint captures");
        let origin = scheduled[0]
            .checkpoint
            .accepted_junction_transient_history();
        assert!(origin.available);
        assert!(origin.resume_blockers.is_empty());
        assert_eq!(origin.bjt_names, ["Q1"]);
        assert_eq!(origin.diode_names, ["D1"]);
        assert_eq!(origin.bjt_history.vbe_prev.len(), 1);
        assert_eq!(origin.diode_history.vd_prev.len(), 1);
        assert_eq!(origin.vbic_snapshot_cache.len(), 1);
        assert!(origin.bjt_history.accepted_dt_prev > 0.0);
        assert!(origin.diode_history.accepted_dt_prev > 0.0);
        match scheduled[0].checkpoint.accepted_integration_runtime() {
            AcceptedIntegrationRuntime::Exact(runtime) => {
                assert_eq!(runtime.accepted_interval_count, 0);
                assert!(runtime.resume_blockers.is_empty());
            }
            phase => panic!("t=0 scheduled checkpoint has unexpected runtime phase {phase:?}"),
        }

        let (first, final_checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, 1.0e-9, 1.0e-9, &crate::NoAbort)
            .expect("first v20 junction segment solves");
        let final_checkpoint = final_checkpoint.into_checkpoint().unwrap();
        let final_history = final_checkpoint.accepted_junction_transient_history();
        assert_eq!(final_history.bjt_history.accepted_dt_prev.to_bits(), 0);
        assert_eq!(final_history.diode_history.accepted_dt_prev.to_bits(), 0);
        assert_eq!(
            final_history.bjt_history.charge_q_prev_prev,
            final_history.bjt_history.charge_q_prev
        );
        assert_eq!(
            final_history.diode_history.qd_prev_prev,
            final_history.diode_history.qd_prev
        );
        assert!(
            final_history
                .bjt_history
                .accepted_terminal_currents
                .iter()
                .all(Option::is_some)
        );
        assert!(
            final_history
                .vbic_snapshot_cache
                .iter()
                .all(Option::is_none)
        );
        match final_checkpoint.accepted_integration_runtime() {
            AcceptedIntegrationRuntime::RestartNormalized(runtime) => {
                assert!(runtime.accepted_interval_count > 0);
                assert!(runtime.resume_blockers.is_empty());
            }
            phase => panic!("final endpoint has unexpected runtime phase {phase:?}"),
        }

        let serialized = TransientCheckpoint::from_text(&final_checkpoint.to_text())
            .expect("v20 junction checkpoint round-trips");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &serialized, 2.0e-9, 1.0e-9, &crate::NoAbort)
            .expect("v20 junction checkpoint resumes");
        for (device, parameter) in [("Q1", "IC"), ("Q1", "IB"), ("D1", "ID")] {
            let uninterrupted = first
                .try_device_op_waveform_named(device, parameter)
                .unwrap_or_else(|| panic!("missing first-segment {device}[{parameter}] trace"));
            let resumed_trace = resumed
                .try_device_op_waveform_named(device, parameter)
                .unwrap_or_else(|| panic!("missing resumed {device}[{parameter}] trace"));
            assert_eq!(
                resumed_trace[0].to_bits(),
                uninterrupted
                    .last()
                    .expect("first segment has samples")
                    .to_bits(),
                "restored seam report changed {device}[{parameter}]"
            );
        }
    }

    #[test]
    fn non_breakpoint_checkpoint_round_trips_promoted_bjt_history_and_exact_suffix() {
        let source = "\
non-breakpoint promoted BJT continuation
VC C 0 1
VB B 0 SIN(-0.2 0.02 100MEG)
VD D 0 SIN(-0.25 0.01 80MEG)
Q1 C B 0 QMOD
D1 D 0 DMOD
.MODEL QMOD NPN LEVEL=1 IS=3e-14 BF=130 CJE=1f CJC=1f TF=0 TR=0
.MODEL DMOD D IS=1e-14 CJO=1f TT=0
.TRAN 0.25n 1n
.PRINT TRAN V(B) IC(Q1) ID(D1)
.END
";
        let netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("promoted BJT checkpoint deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));

        let (uninterrupted, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                1.0e-9,
                0.25e-9,
                TransientStartupMode::OperatingPoint,
                &[0.25e-9],
                &crate::NoAbort,
            )
            .expect("non-breakpoint checkpoint trajectory solves");
        assert_eq!(scheduled.len(), 1);
        let checkpoint = &scheduled[0].checkpoint;
        assert!(checkpoint.time < 1.0e-9);
        let history = checkpoint.accepted_junction_transient_history();
        assert!(history.available);
        assert!(history.resume_blockers.is_empty());
        assert!(history.bjt_history.accepted_dt_prev > 0.0);
        assert!(history.diode_history.accepted_dt_prev > 0.0);
        assert!(
            history.vbic_snapshot_cache[0].is_none(),
            "promoted GP state is retained in the solved nodes and charge history"
        );
        match checkpoint.accepted_integration_runtime() {
            AcceptedIntegrationRuntime::Exact(runtime) => {
                assert!(runtime.accepted_interval_count > 0);
                assert!(runtime.resume_blockers.is_empty());
                // The default trapezoidal run carries no adaptive Trap/Gear
                // controller state at the checkpoint.
                assert!(runtime.trapgear.is_none());
            }
            phase => panic!("non-breakpoint checkpoint has unexpected runtime phase {phase:?}"),
        }

        let serialized = TransientCheckpoint::from_text(&checkpoint.to_text())
            .expect("promoted BJT checkpoint round-trips");
        let continuation = serialized
            .validated_integration_continuation()
            .expect("raw checkpoint continuation validates")
            .expect("non-breakpoint checkpoint has a proposed continuation");
        assert!(
            serialized
                .accepted_junction_transient_history()
                .vbic_snapshot_cache[0]
                .is_none()
        );
        let (resumed, resumed_final) = engine
            .run_tran_resume_with_abort(&netlist, &serialized, 1.0e-9, 0.25e-9, &crate::NoAbort)
            .expect("promoted BJT checkpoint resumes");
        let resumed_final = resumed_final.into_checkpoint().unwrap();
        match resumed_final.accepted_integration_runtime() {
            AcceptedIntegrationRuntime::RestartNormalized(runtime) => assert!(
                runtime.accepted_interval_count
                    > match checkpoint.accepted_integration_runtime() {
                        AcceptedIntegrationRuntime::Exact(runtime) => {
                            runtime.accepted_interval_count
                        }
                        _ => unreachable!("phase asserted above"),
                    }
            ),
            phase => panic!("resumed endpoint has unexpected runtime phase {phase:?}"),
        }
        let seam_index = uninterrupted
            .time
            .iter()
            .position(|time| time.to_bits() == checkpoint.time.to_bits())
            .expect("scheduled accepted time is present in uninterrupted output");
        let expected_time = &uninterrupted.time[seam_index..];
        let q1_uninterrupted = uninterrupted
            .try_device_op_waveform_named("Q1", "IC")
            .expect("uninterrupted Q1[IC] trace exists");
        let q1_resumed = resumed
            .try_device_op_waveform_named("Q1", "IC")
            .expect("resumed Q1[IC] trace exists");
        let first_q1_difference = q1_resumed
            .iter()
            .zip(&q1_uninterrupted[seam_index..])
            .position(|(resumed, uninterrupted)| resumed.to_bits() != uninterrupted.to_bits());
        assert_eq!(
            resumed.time.len(),
            expected_time.len(),
            "restored accepted grid changed at checkpoint {:.17e}: continuation={continuation:?}, uninterrupted suffix={expected_time:?}, resumed={:?}, first Q1[IC] difference={first_q1_difference:?}",
            checkpoint.time,
            resumed.time,
        );
        for (index, (&actual, &expected)) in resumed.time.iter().zip(expected_time).enumerate() {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "restored accepted time changed at suffix row {index}"
            );
        }
        for (device, parameter) in [("Q1", "IC"), ("D1", "ID")] {
            let uninterrupted_trace = uninterrupted
                .try_device_op_waveform_named(device, parameter)
                .unwrap_or_else(|| panic!("missing uninterrupted {device}[{parameter}] trace"));
            let resumed_trace = resumed
                .try_device_op_waveform_named(device, parameter)
                .unwrap_or_else(|| panic!("missing resumed {device}[{parameter}] trace"));
            assert_eq!(resumed_trace.len(), expected_time.len());
            for (index, (&actual, &expected)) in resumed_trace
                .iter()
                .zip(&uninterrupted_trace[seam_index..])
                .enumerate()
            {
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "restored suffix changed {device}[{parameter}] at row {index}"
                );
            }
        }
    }

    #[test]
    fn native_diode_total_current_checkpoint_resume_preserves_exact_suffix() {
        let source = "native diode total-current checkpoint continuation\n\
                      VD D 0 SIN(0 0.05 100MEG)\n\
                      D1 D 0 DMOD\n\
                      .MODEL DMOD D IS=1e-30 N=1 CJO=10p VJ=1 M=0.5 TT=0\n\
                      .TRAN 0.05n 2n\n\
                      .PRINT TRAN V(D) I(D1) ID(D1)\n\
                      .END\n";
        let netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("native diode checkpoint deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let (uninterrupted, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                2.0e-9,
                0.05e-9,
                TransientStartupMode::OperatingPoint,
                &[0.625e-9],
                &crate::NoAbort,
            )
            .expect("native diode checkpoint trajectory solves");
        assert_eq!(scheduled.len(), 1);
        let checkpoint = &scheduled[0].checkpoint;
        let junction_history = checkpoint.accepted_junction_transient_history();
        assert!(junction_history.available);
        assert!(junction_history.resume_blockers.is_empty());
        assert_eq!(junction_history.diode_history.cqd_prev.len(), 1);
        assert!(
            junction_history.diode_history.cqd_prev[0].abs() > 1.0e-8,
            "checkpoint must exercise nonzero accepted diode dQ/dt current"
        );

        let serialized = TransientCheckpoint::from_text(&checkpoint.to_text())
            .expect("native diode checkpoint round-trips");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &serialized, 2.0e-9, 0.05e-9, &crate::NoAbort)
            .expect("native diode checkpoint resumes");
        let seam_index = uninterrupted
            .time
            .iter()
            .position(|time| time.to_bits() == checkpoint.time.to_bits())
            .expect("checkpoint seam is present in uninterrupted result");
        let expected_time = &uninterrupted.time[seam_index..];
        assert_eq!(resumed.time.len(), expected_time.len());
        for (index, (&actual, &expected)) in resumed.time.iter().zip(expected_time).enumerate() {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "resumed accepted time changed at suffix row {index}"
            );
        }

        let uninterrupted_generic = uninterrupted
            .try_branch_current_waveform_named("D1")
            .expect("uninterrupted I(D1) trace exists");
        let resumed_generic = resumed
            .try_branch_current_waveform_named("D1")
            .expect("resumed I(D1) trace exists");
        let uninterrupted_accepted = uninterrupted
            .try_device_op_waveform_named("D1", "ID")
            .expect("uninterrupted ID(D1) trace exists");
        let resumed_accepted = resumed
            .try_device_op_waveform_named("D1", "ID")
            .expect("resumed ID(D1) trace exists");
        for (name, actual, expected) in [
            (
                "I(D1)",
                resumed_generic,
                &uninterrupted_generic[seam_index..],
            ),
            (
                "ID(D1)",
                resumed_accepted,
                &uninterrupted_accepted[seam_index..],
            ),
        ] {
            assert_eq!(actual.len(), expected.len());
            for (index, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "resumed {name} changed at suffix row {index}"
                );
            }
        }
        for (index, (&generic, &accepted)) in
            resumed_generic.iter().zip(resumed_accepted).enumerate()
        {
            assert_eq!(
                generic.to_bits(),
                accepted.to_bits(),
                "resumed I(D1) diverged from accepted ID(D1) at row {index}"
            );
        }
    }

    #[test]
    fn v21_exact_runtime_blockers_are_target_aware_and_time_zero_is_exempt() {
        let stateless = Netlist::parse(
            "stateless behavioral source\nV1 in 0 1\nB1 out 0 V={2*V(in)}\nR1 out 0 1k\n.end",
        )
        .expect("stateless behavioral fixture parses");
        let stateless = Engine::default()
            .build_circuit(&stateless)
            .expect("stateless behavioral fixture builds");
        assert!(Engine::exact_integration_runtime_resume_blockers(&stateless, 1).is_empty());

        let stateful = Netlist::parse(
            "stateful behavioral source\nV1 in 0 1\nB1 out 0 V={SDT(V(in))}\nR1 out 0 1k\n.end",
        )
        .expect("stateful behavioral fixture parses");
        let stateful = Engine::default()
            .build_circuit(&stateful)
            .expect("stateful behavioral fixture builds");
        let blockers = Engine::exact_integration_runtime_resume_blockers(&stateful, 1);
        assert!(
            blockers.is_empty(),
            "SDT history is retained by checkpoint format 50"
        );
        assert!(Engine::exact_integration_runtime_resume_blockers(&stateful, 0).is_empty());

        let stateful_capacitor = Netlist::parse_with_options(
            "stateful capacitor expression\n\
             V1 in 0 1\n\
             R1 out 0 1k\n\
             C1 out 0 C={1p*(1+SDT(V(in)))} IC=0.1\n\
             .end",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("stateful capacitor fixture parses");
        let stateful_capacitor =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
                .build_circuit(&stateful_capacitor)
                .expect("stateful capacitor fixture builds");
        assert!(
            Engine::exact_integration_runtime_resume_blockers(&stateful_capacitor, 1).is_empty()
        );
    }

    #[test]
    fn v21_uic_time_zero_checkpoint_preserves_authenticated_startup_phase() {
        let netlist = Netlist::parse(
            "v21 UIC checkpoint phase\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1p IC=0.2\n.tran 0.1n 0.2n UIC\n.end",
        )
        .expect("UIC phase fixture parses");
        let engine = Engine::default();
        let (_, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                0.2e-9,
                0.1e-9,
                TransientStartupMode::Uic,
                &[0.0],
                &crate::NoAbort,
            )
            .expect("UIC t=0 checkpoint trajectory solves");
        assert_eq!(scheduled.len(), 1);
        let checkpoint = &scheduled[0].checkpoint;
        assert_eq!(checkpoint.startup_mode(), TransientStartupMode::Uic);
        let continuation = checkpoint
            .validated_integration_continuation()
            .expect("UIC t=0 continuation validates")
            .expect("UIC t=0 capture proposes the first interval");
        assert!(continuation.analysis_first_step_pending);
        match checkpoint.accepted_integration_runtime() {
            AcceptedIntegrationRuntime::Exact(runtime) => {
                assert_eq!(runtime.accepted_interval_count, 0);
                assert!(runtime.resume_blockers.is_empty());
            }
            phase => panic!("UIC t=0 checkpoint has unexpected runtime phase {phase:?}"),
        }
    }

    #[test]
    fn native_bjt_authored_lead_mapping_rejects_invalid_solution_nodes() {
        let mut bjt = crate::device::Bjt::new_npn("QBAD".into(), 1, 2, 3);
        bjt.externalize_legacy_base_lead(4, 10.0);
        let error = bjt
            .authored_transient_lead_currents(&[0.0; 2], [0.0; 4], 0.0)
            .expect_err("out-of-range internal lead node must fail closed");
        assert!(
            error.contains("QBAD") && error.contains("node 4"),
            "{error}"
        );
    }

    #[test]
    fn xyce_update_norm_source_distinguishes_damped_newton_from_nox() {
        let candidate_evaluated = Cell::new(false);
        let damped = select_xyce_transient_update_norm(true, Some(3.0), || {
            candidate_evaluated.set(true);
            Some(7.0)
        });
        assert_eq!(damped, Some(3.0));
        assert!(!candidate_evaluated.get());

        let nox = select_xyce_transient_update_norm(false, Some(3.0), || {
            candidate_evaluated.set(true);
            Some(7.0)
        });
        assert_eq!(nox, Some(7.0));
        assert!(candidate_evaluated.get());
    }

    #[test]
    fn xyce_damped_newton_always_solves_a_correction_system() {
        assert!(transient_newton_uses_correction_form(false, false, true));
        assert!(transient_newton_uses_correction_form(false, true, false));
        assert!(transient_newton_uses_correction_form(true, false, false));
        assert!(!transient_newton_uses_correction_form(false, false, false));
    }

    fn run_xyce_legacy_bsim_wildcard(output_cards: &str) -> TransientResult {
        let source = format!(
            "Xyce wildcard excludes legacy BSIM prime nodes\n\
             VDS D 0 0.05\n\
             VGS G 0 1.8\n\
             M1 D G 0 0 B1 L=10u W=50u\n\
             .MODEL B1 NMOS LEVEL=4 TOX=0.03 VDD=5 RSH=35\n\
             .TRAN 1n 2n\n\
             {output_cards}\n\
             .END\n"
        );
        let netlist = Netlist::parse_with_options(
            &source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce legacy BSIM wildcard deck parses");
        Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
            .run_tran(&netlist, 2.0e-9, 1.0e-9)
            .expect("legacy BSIM wildcard transient solves")
    }

    fn assert_only_external_bsim_voltage_traces(result: &TransientResult) {
        for external in ["D", "G"] {
            let trace = result
                .try_voltage_waveform_named(external)
                .unwrap_or_else(|| panic!("missing external waveform {external}"));
            assert_eq!(trace.len(), result.time.len());
        }
        for private in ["M1.__dint", "M1.__sint"] {
            let trace = result
                .try_voltage_waveform_named(private)
                .unwrap_or_else(|| panic!("missing private-node metadata {private}"));
            assert!(
                trace.is_empty(),
                "wildcard must not capture or resource-charge {private}"
            );
        }
        assert_eq!(
            result
                .voltages
                .iter()
                .filter(|trace| !trace.is_empty())
                .count(),
            2,
            "only D and G may contribute voltage traces to the result budget"
        );
    }

    #[test]
    fn save_complete_voltage_wildcard_uses_one_level_pattern_for_bsim_nodes() {
        let result = run_xyce_legacy_bsim_wildcard(".SAVE V(*)");
        assert_only_external_bsim_voltage_traces(&result);
    }

    #[test]
    fn mixed_print_and_save_complete_voltage_wildcards_do_not_capture_bsim_private_nodes() {
        let result = run_xyce_legacy_bsim_wildcard(".PRINT TRAN V(*)\n.SAVE V(*)");
        assert_only_external_bsim_voltage_traces(&result);
    }

    fn run_xyce_team_memristor_capture(output_cards: &str) -> TransientResult {
        let source = format!(
            "Xyce wildcard excludes builder-generated TEAM state\n\
             .MODEL MRM1 MEMRISTOR LEVEL=2 RON=50 ROFF=1k\n\
             YMEMRISTOR MR1 IN 0 MRM1 IVRELATION=1\n\
             V1 IN 0 DC 0.2\n\
             .TRAN 1n 4n\n\
             {output_cards}\n\
             .END\n"
        );
        let netlist = Netlist::parse_with_options(
            &source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce TEAM wildcard deck parses");
        let namespace = crate::netlist::collect_output_node_namespace_with_limits_and_abort(
            &netlist,
            crate::resource::ResourceLimits::default(),
            &NoAbort,
        )
        .expect("TEAM public-node namespace elaborates");
        assert!(namespace.external().contains("IN"));
        assert!(!namespace.external().contains("YMEMRISTOR!MR1_X"));
        Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
            .run_tran(&netlist, 4.0e-9, 1.0e-9)
            .expect("TEAM wildcard transient solves")
    }

    fn xyce_team_resistance_noise_deck(seed: i32, enabled: bool) -> Netlist {
        Netlist::parse_validated(&format!(
            "TEAM resistance RTN\n\
             V1 in 0 1\n\
             .model mrm1 memristor level=2 ron=100 roff=200 xon=0 xoff=1 \
             ion=-1 ioff=1 kon=-1 koff=1 alphaon=1 alphaoff=1 wt=0 \
             resnoise={} resseed={seed} reslambda=1 restd=0.7n reseptd=1p \
             resdelta=2 resdeltagrad=0.2\n\
             YMEMRISTOR mr1 in 0 mrm1\n\
             .tran 0.25n 8n\n\
             .end\n",
            u8::from(enabled)
        ))
        .expect("TEAM resistance-noise fixture validates")
    }

    fn team_resistance_bits(result: &TransientResult) -> Vec<u64> {
        result
            .try_store_waveform_named("YMEMRISTOR!MR1:R")
            .expect("TEAM resistance store trace")
            .iter()
            .map(|value| value.to_bits())
            .collect()
    }

    #[test]
    fn xyce_team_resistance_noise_seed_replays_and_changes_streams() {
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let deck = xyce_team_resistance_noise_deck(41, true);
        let first = engine
            .run_tran(&deck, 8.0e-9, 0.25e-9)
            .expect("first TEAM RTN transient solves");
        let repeat = engine
            .run_tran(&deck, 8.0e-9, 0.25e-9)
            .expect("repeated TEAM RTN transient solves");
        assert_eq!(first.time, repeat.time);
        assert_eq!(team_resistance_bits(&first), team_resistance_bits(&repeat));

        let different = engine
            .run_tran(&xyce_team_resistance_noise_deck(42, true), 8.0e-9, 0.25e-9)
            .expect("different-seed TEAM RTN transient solves");
        assert_ne!(
            team_resistance_bits(&first),
            team_resistance_bits(&different),
            "different RESSEED values must select different dwell trajectories"
        );
    }

    #[test]
    fn xyce_team_zero_noise_preserves_transient_bit_pattern() {
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let with_disabled_parameters = xyce_team_resistance_noise_deck(99, false);
        let baseline = Netlist::parse_validated(
            "TEAM deterministic baseline\n\
             V1 in 0 1\n\
             .model mrm1 memristor level=2 ron=100 roff=200 xon=0 xoff=1 \
             ion=-1 ioff=1 kon=-1 koff=1 alphaon=1 alphaoff=1 wt=0\n\
             YMEMRISTOR mr1 in 0 mrm1\n\
             .tran 0.25n 8n\n\
             .end\n",
        )
        .expect("deterministic TEAM baseline validates");
        let expected = engine
            .run_tran(&baseline, 8.0e-9, 0.25e-9)
            .expect("deterministic TEAM baseline solves");
        let actual = engine
            .run_tran(&with_disabled_parameters, 8.0e-9, 0.25e-9)
            .expect("disabled TEAM RTN transient solves");
        assert_eq!(expected.time, actual.time);
        assert_eq!(
            team_resistance_bits(&expected),
            team_resistance_bits(&actual)
        );
    }

    #[test]
    fn xyce_team_noise_checkpoint_resume_matches_uninterrupted_suffix() {
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let deck = xyce_team_resistance_noise_deck(71, true);
        let (uninterrupted, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                8.0e-9,
                0.25e-9,
                TransientStartupMode::OperatingPoint,
                &[3.0e-9],
                &crate::NoAbort,
            )
            .expect("TEAM RTN checkpoint trajectory solves");
        let checkpoint = TransientCheckpoint::from_text(&scheduled[0].checkpoint.to_text())
            .expect("TEAM RTN checkpoint round-trips");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 8.0e-9, 0.25e-9, &crate::NoAbort)
            .expect("TEAM RTN checkpoint resumes");
        let seam = uninterrupted
            .time
            .iter()
            .position(|time| time.to_bits() == checkpoint.time.to_bits())
            .expect("checkpoint accepted time is present in uninterrupted result");
        assert_eq!(&uninterrupted.time[seam..], resumed.time.as_slice());
        assert_eq!(
            &team_resistance_bits(&uninterrupted)[seam..],
            team_resistance_bits(&resumed).as_slice()
        );
    }

    #[test]
    fn xyce_team_noise_honors_abort_and_checkpoint_parse_limits() {
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let deck = xyce_team_resistance_noise_deck(5, true);
        let error = engine
            .run_tran_with_abort(&deck, 8.0e-9, 0.25e-9, &crate::abort_signal::ImmediateAbort)
            .expect_err("an immediate abort must cancel TEAM RTN transient startup");
        assert!(matches!(error, SimulationError::Aborted));

        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&deck, 1.0e-9, 0.25e-9, &crate::NoAbort)
            .expect("bounded TEAM RTN checkpoint captures");
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let hostile = checkpoint.to_text().replacen(
            "xyce_team_resistance_noise_states 1",
            &format!("xyce_team_resistance_noise_states {}", usize::MAX),
            1,
        );
        let error = TransientCheckpoint::from_text(&hostile)
            .expect_err("hostile TEAM RTN checkpoint count must fail before allocation");
        assert!(
            error.contains("declares") && error.contains("rows"),
            "unexpected bounded-parser diagnostic: {error}"
        );
    }

    fn assert_team_wildcard_avoids_private_state(result: &TransientResult) {
        assert_eq!(
            result
                .try_voltage_waveform_named("IN")
                .expect("authored IN waveform exists")
                .len(),
            result.time.len()
        );
        assert!(
            result
                .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
                .expect("builder-generated TEAM state remains in solver metadata")
                .is_empty(),
            "V(*) must not capture or resource-charge builder-generated TEAM state"
        );
        assert_eq!(
            result
                .voltages
                .iter()
                .filter(|trace| !trace.is_empty())
                .count(),
            1,
            "only the authored IN node may contribute a voltage trace"
        );
    }

    #[test]
    fn save_complete_voltage_wildcard_excludes_no_dot_team_private_state() {
        let wildcard = run_xyce_team_memristor_capture(".SAVE V(*)");
        assert_team_wildcard_avoids_private_state(&wildcard);

        let save_all = run_xyce_team_memristor_capture(".SAVE ALL");
        assert_eq!(save_all.time, wildcard.time);
        assert_eq!(
            save_all
                .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
                .expect("SAVE ALL TEAM state waveform")
                .len(),
            save_all.time.len(),
            "SAVE ALL must preserve builder-private state capture"
        );
        assert_eq!(
            save_all.voltages.iter().map(Vec::len).sum::<usize>(),
            wildcard
                .voltages
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_add(wildcard.time.len()),
            "SAVE V(*) must avoid charging exactly one TEAM state waveform"
        );
    }

    #[test]
    fn mixed_print_and_save_wildcards_exclude_no_dot_team_private_state() {
        let wildcard = run_xyce_team_memristor_capture(".PRINT TRAN V(*)\n.SAVE V(*)");
        assert_team_wildcard_avoids_private_state(&wildcard);

        let exact_private = run_xyce_team_memristor_capture(".SAVE N(YMEMRISTOR!MR1_X)");
        assert_eq!(
            exact_private
                .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
                .expect("exact TEAM state waveform")
                .len(),
            exact_private.time.len(),
            "an intentional exact private-node probe must remain capturable"
        );
    }

    #[test]
    fn xyce_print_voltage_wildcard_excludes_generated_laplace_state_from_output_and_budget() {
        let parse = |output_card: &str| {
            let source = format!(
                "Xyce V(*) excludes parser-generated LAPLACE state\n\
                 VIN IN 0 PULSE(0 1 0 1n 1n 10u 20u)\n\
                 E1 OUT 0 LAPLACE {{V(IN)}} = {{1/(1+s/1e6)}}\n\
                 RLOAD OUT 0 1k\n\
                 .TRAN 100n 1u\n\
                 {output_card}\n\
                 .END\n"
            );
            Netlist::parse_with_options(
                &source,
                crate::netlist::NetlistParseOptions {
                    expression_dialect: crate::config::ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("Xyce LAPLACE wildcard deck parses")
        };
        let engine =
            || Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));

        let wildcard_netlist = parse(".PRINT TRAN V(*)");
        let wildcard = engine()
            .run_tran(&wildcard_netlist, 1.0e-6, 1.0e-7)
            .expect("LAPLACE wildcard transient solves");
        for external in ["IN", "OUT"] {
            assert_eq!(
                wildcard
                    .try_voltage_waveform_named(external)
                    .unwrap_or_else(|| panic!("missing external waveform {external}"))
                    .len(),
                wildcard.time.len()
            );
        }
        let state = wildcard
            .try_voltage_waveform_named("E1.__X1")
            .expect("generated LAPLACE state remains in solver metadata");
        assert!(state.is_empty(), "V(*) must not capture generated state");

        let projected = crate::analysis::evaluate_tran_output_requests_with_abort(
            &wildcard_netlist,
            &wildcard,
            crate::resource::ResourceLimits::default(),
            &NoAbort,
        )
        .expect("LAPLACE V(*) output projection succeeds");
        assert_eq!(
            projected.len(),
            2,
            "only authored IN and OUT may be emitted as wildcard columns"
        );

        let save_all_netlist = parse(".SAVE ALL");
        let save_all = engine()
            .run_tran(&save_all_netlist, 1.0e-6, 1.0e-7)
            .expect("SAVE ALL LAPLACE counterfactual solves");
        assert_eq!(save_all.time, wildcard.time);
        assert_eq!(
            save_all
                .try_voltage_waveform_named("E1.__X1")
                .expect("SAVE ALL state waveform")
                .len(),
            save_all.time.len()
        );
        let retained_voltage_values = |result: &TransientResult| {
            result
                .voltages
                .iter()
                .map(Vec::len)
                .fold(0usize, usize::saturating_add)
        };
        assert_eq!(
            retained_voltage_values(&save_all),
            retained_voltage_values(&wildcard).saturating_add(wildcard.time.len()),
            "wildcard capture must avoid charging exactly one generated state voltage waveform"
        );
        assert!(
            Engine::transient_result_value_count(&save_all)
                >= Engine::transient_result_value_count(&wildcard)
                    .saturating_add(wildcard.time.len()),
            "SAVE ALL counterfactual must charge at least the generated state waveform"
        );
    }

    #[test]
    fn xyce_print_complete_voltage_wildcard_does_not_capture_bsim_private_nodes() {
        let netlist = Netlist::parse_with_options(
            "Xyce V(*) excludes legacy BSIM prime nodes\n\
             VDS D 0 0.05\n\
             VGS G 0 1.8\n\
             M1 D G 0 0 B1 L=10u W=50u\n\
             .MODEL B1 NMOS LEVEL=4 TOX=0.03 VDD=5 RSH=35\n\
             .TRAN 1n 2n\n\
             .PRINT TRAN V(*)\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce legacy BSIM wildcard deck parses");

        let baseline =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
                .run_tran(&netlist, 2.0e-9, 1.0e-9)
                .expect("external-only wildcard transient solves");
        for external in ["D", "G"] {
            let trace = baseline
                .try_voltage_waveform_named(external)
                .unwrap_or_else(|| panic!("missing external waveform {external}"));
            assert_eq!(trace.len(), baseline.time.len());
        }
        for private in ["M1.__dint", "M1.__sint"] {
            let trace = baseline
                .try_voltage_waveform_named(private)
                .unwrap_or_else(|| panic!("missing private-node metadata {private}"));
            assert!(
                trace.is_empty(),
                "V(*) must not capture or resource-charge {private}"
            );
        }

        let retained = Engine::transient_result_value_count(&baseline);
        assert_eq!(
            baseline
                .voltages
                .iter()
                .filter(|trace| !trace.is_empty())
                .count(),
            2,
            "only D and G may contribute voltage traces to the result budget"
        );
        // Leave less than two waveform lengths of headroom for projection
        // bookkeeping. Retaining both prime-node traces would necessarily
        // cross this ceiling.
        let tight_limit = retained
            .saturating_add(baseline.time.len())
            .saturating_add(baseline.time.len() / 2);
        assert!(
            retained.saturating_add(baseline.time.len().saturating_mul(2)) > tight_limit,
            "capturing both private prime-node traces would exceed the tight budget"
        );
        let mut tight = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
        tight.resource_limits.max_result_values = tight_limit;
        let bounded = Engine::new(tight)
            .run_tran(&netlist, 2.0e-9, 1.0e-9)
            .expect("external-only capture fits the exact retained-value budget");
        assert_eq!(Engine::transient_result_value_count(&bounded), retained);
        assert!(
            bounded
                .try_voltage_waveform_named("M1.__dint")
                .is_some_and(<[_]>::is_empty)
        );
        assert!(
            bounded
                .try_voltage_waveform_named("M1.__sint")
                .is_some_and(<[_]>::is_empty)
        );
    }

    #[test]
    fn xyce_nox_bad_candidate_recovery_never_reuses_a_stale_update_norm() {
        let candidate_evaluated = Cell::new(false);
        let nonfinite = xyce_nox_recovered_update_norm(true, || {
            candidate_evaluated.set(true);
            Some(7.0)
        });
        assert_eq!(nonfinite, Some(Value::INFINITY));
        assert!(!candidate_evaluated.get());

        let finite = xyce_nox_recovered_update_norm(false, || {
            candidate_evaluated.set(true);
            Some(7.0)
        });
        assert_eq!(finite, Some(7.0));
        assert!(candidate_evaluated.get());
    }

    #[test]
    fn xyce_damped_newton_correction_form_handles_a_noninductive_diode_step() {
        let netlist = Netlist::parse(
            "Xyce noninductive DampedNewton correction form\n\
             V1 in 0 PULSE(0 1 1n 100p 100p 10n 20n)\n\
             R1 in out 1k\n\
             D1 out 0 DM\n\
             .MODEL DM D(IS=1e-12 N=1)\n\
             .TRAN 250p 3n\n\
             .END\n",
        )
        .expect("diode transient deck parses");
        let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
        config.transient_nonlinear_nox = Some(false);
        let engine = Engine::new(config);
        let result = engine
            .run_tran(&netlist, 3.0e-9, 2.5e-10)
            .expect("Xyce diode transient solves");
        let output = result
            .try_voltage_waveform_named("out")
            .expect("output waveform exists");
        assert!(output.iter().all(|value| value.is_finite()));
        assert!(
            output
                .last()
                .is_some_and(|value| *value > 0.4 && *value < 0.9),
            "diode output should settle to a physical forward voltage, got {:?}",
            output.last()
        );
    }

    #[test]
    fn xyce_correction_form_preserves_exact_prescribed_behavioral_voltage() {
        let netlist = Netlist::parse(
            "Xyce prescribed behavioral voltage projection\n\
             BV1 1 0 V={SPICE_SIN(0,10,1kHz)}\n\
             R1 1 0 1\n\
             .TRAN 1u 5m\n\
             .END\n",
        )
        .expect("behavioral sine deck parses");
        let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
        config.transient_nonlinear_nox = Some(false);
        let result = Engine::new(config)
            .run_tran(&netlist, 5.0e-3, 1.0e-6)
            .expect("behavioral sine transient solves");
        let output = result
            .try_voltage_waveform_named("1")
            .expect("behavioral source output exists");

        assert_eq!(result.time.last().copied(), Some(5.0e-3));
        assert_eq!(
            output.last().copied().map(Value::to_bits),
            Some(0xbd0b_939b_afcf_cfcb),
            "accepted output must retain the expression kernel's exact value"
        );
    }

    #[test]
    fn breakpoint_landings_keep_their_order_then_restart_after_acceptance() {
        for policy in [
            TimestepPolicy::Native,
            TimestepPolicy::Ngspice,
            TimestepPolicy::Xyce,
        ] {
            assert!(!Engine::breakpoint_landing_forces_order_one(
                policy,
                BreakpointLanding::Smooth
            ));
            let landing_order = Engine::step_trapezoidal_order(
                IntegrationMethod::Trapezoidal,
                2,
                Engine::breakpoint_landing_forces_order_one(policy, BreakpointLanding::Smooth),
            );
            assert_eq!(landing_order, 2, "{policy:?}");
            let leaving_order =
                Engine::next_trapezoidal_order_after_accepted_step(landing_order, true, true);
            assert_eq!(leaving_order, 1, "{policy:?}");
        }
        // A landing point that can already hold its producer's change — a
        // Verilog-A model event or a behavioral expression's clock — is solved at
        // order one in the default policy; both reference policies keep
        // their order on every landing.
        for landing in [
            BreakpointLanding::AnalogModelEvent,
            BreakpointLanding::ExpressionClock,
        ] {
            assert!(
                Engine::breakpoint_landing_forces_order_one(TimestepPolicy::Native, landing),
                "{landing:?}"
            );
            for policy in [TimestepPolicy::Ngspice, TimestepPolicy::Xyce] {
                assert!(
                    !Engine::breakpoint_landing_forces_order_one(policy, landing),
                    "{policy:?} {landing:?}"
                );
            }
        }

        assert_eq!(
            Engine::step_trapezoidal_order(IntegrationMethod::Trapezoidal, 2, false),
            2
        );
        assert_eq!(
            Engine::step_trapezoidal_order(IntegrationMethod::Trapezoidal, 2, true),
            1
        );
    }

    #[test]
    fn xyce_authored_output_and_timeint_points_land_without_replacing_adaptive_history() {
        fn run_with_options(options: &str) -> (Netlist, TransientResult) {
            let source = format!(
                "Xyce authored transient schedule\n\
                 VOFF A 0 2.0\n\
                 VEXP 1 A EXP(0.0 5.0 0 1ms 1s)\n\
                 R1 1 2 1\n\
                 C1 2 0 1\n\
                 .TRAN 1ms 5ms\n\
                 {options}\n\
                 .END\n"
            );
            let netlist = Netlist::parse(&source).expect("scheduled transient deck parses");
            let engine =
                Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
            let result = engine
                .run_tran(&netlist, 5.0e-3, 1.0e-3)
                .expect("scheduled transient solves adaptively");
            (netlist, result)
        }

        let requested = [1.0e-3, 2.0e-3, 3.0e-3, 4.0e-3];
        let (output_netlist, output_result) =
            run_with_options(".OPTIONS OUTPUT OUTPUTTIMEPOINTS=1ms,2ms,3ms,4ms");
        let (_, breakpoint_result) =
            run_with_options(".OPTIONS TIMEINT BREAKPOINTS=1ms,2ms,3ms,4ms");

        for result in [&output_result, &breakpoint_result] {
            assert_eq!(result.time.first().copied(), Some(0.0));
            assert_eq!(result.time.last().copied(), Some(5.0e-3));
            assert!(
                result.time.len() > 6,
                "authored stops must preserve adaptive accepted history: {:?}",
                result.time
            );
            for requested_time in requested {
                assert!(
                    result
                        .time
                        .binary_search_by(|time| time.total_cmp(&requested_time))
                        .is_ok(),
                    "solver missed authored breakpoint {requested_time}: {:?}",
                    result.time
                );
            }

            let voltage = result
                .try_voltage_waveform_named("1")
                .expect("source node waveform exists");
            for requested_time in requested.into_iter().chain([5.0e-3]) {
                let index = result
                    .time
                    .binary_search_by(|time| time.total_cmp(&requested_time))
                    .expect("requested time is retained");
                let expected = 2.0 + 5.0 * (1.0 - (-requested_time / 1.0e-3).exp());
                assert!(
                    (voltage[index] - expected).abs() <= 1.0e-9,
                    "t={requested_time}: got {}, expected {expected}",
                    voltage[index]
                );
            }
        }

        let output = output_result
            .output_projection(
                &output_netlist.options.output_time_points,
                output_netlist.options.output_interval_schedule.as_ref(),
                0.0,
                5.0e-3,
                SimulationConfig::default()
                    .resource_limits
                    .max_result_values,
            )
            .expect("OUTPUTTIMEPOINTS projection succeeds");
        assert_eq!(output.times().len(), 5);
        assert_eq!(output_result.time.len(), breakpoint_result.time.len());
    }

    #[test]
    fn xyce_output_schedule_fails_closed_for_unimplemented_time_window_edges() {
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        for analysis in [".TRAN 100u 2ms 500u", ".TRAN 100u 2ms\n.TRAN 100u 3ms"] {
            let netlist = Netlist::parse(&format!(
                "Xyce output schedule edge\n\
                 V1 1 0 1\n\
                 R1 1 0 1\n\
                 {analysis}\n\
                 .OPTIONS OUTPUT OUTPUTTIMEPOINTS=0,1ms\n\
                 .END\n"
            ))
            .expect("scheduled edge deck parses");
            let error = engine
                .run_tran(&netlist, 2.0e-3, 100.0e-6)
                .expect_err("ambiguous output window must fail closed");
            assert!(error.to_string().contains("OUTPUTTIMEPOINTS"));
        }

        let future = Netlist::parse(
            "Xyce future output schedule\n\
             V1 1 0 1\n\
             R1 1 0 1\n\
             .TRAN 100u 2ms\n\
             .OPTIONS OUTPUT OUTPUTTIMEPOINTS=1ms,3ms\n\
             .END\n",
        )
        .expect("future schedule parses");
        let error = engine
            .run_tran(&future, 2.0e-3, 100.0e-6)
            .expect_err("future output schedule must fail closed");
        assert!(error.to_string().contains("exceeds"));

        let tolerance_collision = Netlist::parse(
            "Xyce colliding output schedule\n\
             V1 1 0 1\n\
             R1 1 0 1\n\
             .TRAN 100u 2ms\n\
             .OPTIONS OUTPUT OUTPUTTIMEPOINTS=1e-21\n\
             .OPTIONS TIMEINT BREAKPOINTS=5e-21\n\
             .END\n",
        )
        .expect("colliding schedule parses");
        let error = engine
            .run_tran(&tolerance_collision, 2.0e-3, 100.0e-6)
            .expect_err("nonexact tolerance-colliding output stop must fail closed");
        assert!(error.to_string().contains("exactly representable"));
    }

    #[test]
    fn xyce_node_ic_constrains_the_complete_linear_t0_solution() {
        let netlist = Netlist::parse(
            "Xyce direct and scoped node IC constraints\n\
             V1 direct_source 0 0\n\
             R1 direct_source direct_out 1k\n\
             R2 direct_ic direct_out 10\n\
             C1 direct_tail direct_ic 1u\n\
             R3 direct_tail 0 10\n\
             .IC V(direct_ic)=0.5\n\
             V2 scoped_source 0 0\n\
             R4 scoped_source scoped_out 1k\n\
             X1 scoped_out scoped_tail IC_CELL PARAMS: VMID=0.5\n\
             R5 scoped_tail 0 10\n\
             .SUBCKT IC_CELL in out PARAMS: VMID=5\n\
             RS in mid 10\n\
             CS mid out 1u\n\
             .IC V(mid)={VMID}\n\
             .ENDS\n\
             .TRAN 0 10u\n\
             .END\n",
        )
        .expect("linear IC deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 10.0e-6, 1.0e-6)
            .expect("linear IC-constrained transient solves");
        let expected = 50.0 / 101.0;

        for node in ["direct_out", "scoped_out"] {
            let waveform = result
                .try_voltage_waveform_named(node)
                .expect("IC response waveform exists");
            assert!(
                (waveform[0] - expected).abs() <= 1.0e-12,
                "{node} must be solved consistently around its t=0 IC: got {:.17e}, expected {:.17e}",
                waveform[0],
                expected
            );
        }
        assert_eq!(
            result
                .try_voltage_waveform_named("direct_ic")
                .expect("direct IC node exists")[0]
                .to_bits(),
            0.5f64.to_bits()
        );
        assert_eq!(
            result
                .try_voltage_waveform_named("X1.mid")
                .expect("scoped IC node exists")[0]
                .to_bits(),
            0.5f64.to_bits()
        );
    }

    #[test]
    fn xyce_node_ic_remains_hard_during_nonlinear_t0_newton() {
        let netlist = Netlist::parse(
            "Xyce nonlinear node IC constraint\n\
             V1 source 0 0\n\
             R1 source out 1k\n\
             R2 held out 10\n\
             D1 out 0 DM\n\
             .MODEL DM D(IS=1e-12 N=1)\n\
             .IC V(held)=0.5\n\
             .TRAN 0 1u\n\
             .END\n",
        )
        .expect("nonlinear IC deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 1.0e-6, 1.0e-7)
            .expect("nonlinear IC-constrained transient solves");
        let held = result
            .try_voltage_waveform_named("held")
            .expect("held waveform exists")[0];
        let out = result
            .try_voltage_waveform_named("out")
            .expect("out waveform exists")[0];
        assert_eq!(held.to_bits(), 0.5f64.to_bits());

        let thermal_voltage = 1.380_649e-23 * 300.15 / 1.602_176_634e-19;
        let diode_current = 1.0e-12 * ((out / thermal_voltage).exp() - 1.0);
        let kcl = out / 1.0e3 + (out - held) / 10.0 + diode_current;
        assert!(
            kcl.abs() <= 1.0e-10,
            "neighboring nonlinear t=0 state violates the IC-constrained KCL: out={out:.17e}, residual={kcl:.17e}"
        );
    }

    #[test]
    fn xyce_nodeset_remains_seed_only_for_a_linear_t0_solution() {
        let netlist = Netlist::parse(
            "Xyce linear NODESET seed\n\
             V1 source 0 0\n\
             R1 source out 1k\n\
             R2 hinted out 10\n\
             R3 hinted 0 10\n\
             .NODESET V(hinted)=0.5\n\
             .TRAN 0 1u\n\
             .END\n",
        )
        .expect("linear NODESET deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 1.0e-6, 1.0e-7)
            .expect("linear NODESET transient solves");
        for node in ["hinted", "out"] {
            let initial = result
                .try_voltage_waveform_named(node)
                .expect("NODESET test node exists")[0];
            assert!(
                initial.abs() <= 1.0e-14,
                "NODESET must not replace the final linear equation at {node}: {initial:.17e}"
            );
        }
    }

    #[test]
    fn xyce_capacitor_ic_floating_terminal_is_constrained_at_start_then_held_by_companion() {
        let netlist = Netlist::parse(
            "floating capacitor IC transient\n\
             V1 fixed 0 1\n\
             C1 fixed floating 1 IC=0\n\
             .TRAN 100u 1m\n\
             .END\n",
        )
        .expect("deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 1.0e-3, 1.0e-4)
            .expect("floating IC capacitor transient solves");
        let fixed = result
            .try_voltage_waveform_named("fixed")
            .expect("fixed waveform exists");
        let floating = result
            .try_voltage_waveform_named("floating")
            .expect("floating waveform exists");

        assert!(result.time.len() > 1);
        for (sample, (&fixed, &floating)) in fixed.iter().zip(floating).enumerate() {
            assert!(
                (fixed - 1.0).abs() <= 1.0e-10,
                "sample {sample}: fixed source changed to {fixed:.17e}"
            );
            assert!(
                (floating - 1.0).abs() <= 1.0e-10,
                "sample {sample}: IC-constrained floating node changed to {floating:.17e}"
            );
        }

        let current = result
            .try_branch_current_waveform_named("C1")
            .expect("capacitor branch-current waveform exists");
        assert_eq!(current.len(), result.time.len());
        assert!(
            current.iter().all(|value| value.abs() <= 1.0e-10),
            "zero-voltage constant capacitor should carry no current: {current:?}"
        );
    }

    #[test]
    fn xyce_capacitor_ic_branch_handoff_allows_parallel_capacitor_rc_decay() {
        let netlist = Netlist::parse(
            "Xyce IC branch to capacitor companion handoff\n\
             V1 fixed 0 1\n\
             C1 fixed out 0.5 IC=0\n\
             C2 fixed out 0.5\n\
             R1 out 0 1\n\
             .OPTIONS TIMEINT ABSTOL=1e-12 RELTOL=1e-6\n\
             .TRAN 0 2 1m\n\
             .END\n",
        )
        .expect("deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 2.0, 1.0e-3)
            .expect("IC branch must hand off to the transient capacitor companion");
        let out = result
            .try_voltage_waveform_named("out")
            .expect("out waveform exists");
        assert!((out[0] - 1.0).abs() <= 1.0e-10);
        for (&time, &voltage) in result.time.iter().zip(out) {
            let expected = (-time).exp();
            assert!(
                (voltage - expected).abs() <= 2.0e-3,
                "at t={time:.9e}, expected {expected:.9e}, got {voltage:.9e}"
            );
        }
    }

    #[test]
    fn xyce_behavioral_capacitor_current_uses_physical_companion_current() {
        let netlist = Netlist::parse(
            "behavioral capacitor lead current\n\
             C1 n 0 1 IC=1\n\
             R1 n 0 1\n\
             B1 sense 0 I={I(C1)}\n\
             RS sense 0 1\n\
             .TRAN 0 0.1 1m\n\
             .END\n",
        )
        .expect("deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 0.1, 1.0e-3)
            .expect("behavioral I(C1) transient solves");
        let capacitor_node = result.try_voltage_waveform_named("n").unwrap();
        let sense = result.try_voltage_waveform_named("sense").unwrap();
        for (&expected, &actual) in capacitor_node.iter().zip(sense) {
            assert!(
                (actual - expected).abs() <= 1.0e-8,
                "behavioral I(C1) was not the physical capacitor current: expected sense={expected}, got {actual}"
            );
        }
    }

    #[test]
    fn xyce_capacitor_current_checkpoint_resume_starts_from_restored_history() {
        let netlist = Netlist::parse(
            "checkpointed capacitor current\nC1 n 0 1 IC=1\nR1 n 0 1\n.TRAN 0 0.1 1m\n.END\n",
        )
        .expect("deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let (first, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, 0.05, 1.0e-3, &crate::NoAbort)
            .expect("first segment solves");
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 0.1, 1.0e-3, &crate::NoAbort)
            .expect("resumed segment solves");
        let before = *first
            .try_branch_current_waveform_named("C1")
            .unwrap()
            .last()
            .unwrap();
        let after = resumed.try_branch_current_waveform_named("C1").unwrap()[0];
        assert!(
            before.abs() > 0.5,
            "test must retain nonzero current: {before}"
        );
        assert!(
            (after - before).abs() <= 1.0e-12,
            "resume current discontinuity: before={before}, resumed={after}"
        );
    }

    #[test]
    fn authored_restart_resume_allows_only_the_dedicated_compatible_identity() {
        let first = Netlist::parse(
            "authored restart API\n\
             V1 in 0 PULSE(0 1 0 1u 1u 20u 50u)\n\
             R1 in out 1k\n\
             C1 out 0 1n\n\
             .TRAN 1u 20u\n\
             .PRINT TRAN V(out)\n\
             .OPTIONS RESTART JOB=restart_api INITIAL_INTERVAL=5u\n\
             .END\n",
        )
        .expect("checkpoint-writer deck parses");
        let restarted = Netlist::parse(
            "authored restart API\n\
             V1 in 0 PULSE(0 1 0 1u 1u 20u 50u)\n\
             R1 in out 1k\n\
             C1 out 0 1n\n\
             .TRAN 1u 50u\n\
             .PRINT TRAN V(out)\n\
             .OPTIONS RESTART FILE=restart_api2e-05\n\
             .END\n",
        )
        .expect("restart-reader deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&first, 20.0e-6, 1.0e-6, &crate::NoAbort)
            .expect("checkpoint-writer segment solves");
        let checkpoint = checkpoint.into_checkpoint().unwrap();

        let exact_error = engine
            .run_tran_resume_with_abort(&restarted, &checkpoint, 50.0e-6, 1.0e-6, &crate::NoAbort)
            .expect_err("ordinary resume must remain exact-source strict");
        assert!(
            exact_error.to_string().contains("different netlist"),
            "unexpected exact resume error: {exact_error}"
        );

        let (continued, _) = engine
            .run_tran_restart_resume_with_abort(&restarted, &checkpoint, 50.0e-6, 1.0e-6, &NoAbort)
            .expect("dedicated authored-restart API accepts the compatible deck");
        assert_eq!(continued.time.first().copied(), Some(checkpoint.time));
        assert_eq!(continued.time.last().copied(), Some(50.0e-6));
        assert!(
            continued.time.len() > 1,
            "restart must advance past its seam"
        );
    }

    #[test]
    fn bug_1284_scheduled_restart_preserves_nonquiescent_lossless_line_history() {
        let deck = |stop: &str, restart: &str| {
            format!(
                "Transmission Line Circuit\n\
                 VIN 1 0 PULSE(0 5 0 0.1N 0.1N 5N 25N)\n\
                 RIN 1 2 50\n\
                 TLINE 2 0 3 0 Z0=50 TD=10N\n\
                 RL 3 0 50\n\
                 .TRAN 0.25N {stop}\n\
                 .PRINT TRAN V(2) V(3)\n\
                 {restart}\n\
                 .END\n"
            )
        };
        let baseline = Netlist::parse(&deck("50N", "")).expect("baseline parses");
        let first = Netlist::parse(&deck(
            "20N",
            ".OPTIONS RESTART JOB=trans_test INITIAL_INTERVAL=5N",
        ))
        .expect("checkpoint writer parses");
        let restarted = Netlist::parse(&deck("50N", ".OPTIONS RESTART FILE=trans_test5e-09"))
            .expect("restart reader parses");
        let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
        config.integration_method = IntegrationMethod::Gear2;
        let engine = Engine::new(config);
        let baseline_result = engine
            .run_tran(&baseline, 50.0e-9, 0.25e-9)
            .expect("uninterrupted BUG_1284 baseline solves");
        let schedule = [0.0, 5.0e-9, 10.0e-9, 15.0e-9, 20.0e-9];
        let (_, checkpoints) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &first,
                20.0e-9,
                0.25e-9,
                TransientStartupMode::OperatingPoint,
                &schedule,
                &crate::NoAbort,
            )
            .expect("one continuous first run captures the restart schedule");
        assert_eq!(checkpoints.len(), schedule.len());
        for (index, (scheduled, requested)) in checkpoints.iter().zip(schedule).enumerate() {
            assert_eq!(scheduled.nominal_time.to_bits(), requested.to_bits());
            assert!(scheduled.checkpoint.time >= requested);
            if let Some(next_nominal) = schedule.get(index + 1) {
                assert!(scheduled.checkpoint.time < *next_nominal);
            }
        }

        let checkpoint = TransientCheckpoint::from_text(&checkpoints[1].checkpoint.to_text())
            .expect("the nonquiescent 5 ns checkpoint survives serialization");
        let checkpoint_time = checkpoint.time;
        let (continued, _) = engine
            .run_tran_restart_resume_with_abort(&restarted, &checkpoint, 50.0e-9, 0.25e-9, &NoAbort)
            .expect("the 5 ns lossless-line state resumes to the extended horizon");
        assert_eq!(continued.time.first().copied(), Some(checkpoint_time));
        assert_eq!(continued.time.last().copied(), Some(50.0e-9));

        fn interpolate(time: &[Value], values: &[Value], target: Value) -> Value {
            match time.binary_search_by(|probe| probe.total_cmp(&target)) {
                Ok(index) => values[index],
                Err(upper) => {
                    let lower = upper - 1;
                    let fraction = (target - time[lower]) / (time[upper] - time[lower]);
                    values[lower] + fraction * (values[upper] - values[lower])
                }
            }
        }
        fn xyce_normalized_rms(
            good_time: &[Value],
            good: &[Value],
            test_time: &[Value],
            test: &[Value],
        ) -> Value {
            let errors = test_time
                .iter()
                .zip(test)
                .map(|(&time, &actual)| {
                    let expected = interpolate(good_time, good, time);
                    let difference = expected - actual;
                    if difference.abs() < 1.0e-12 {
                        0.0
                    } else {
                        difference / (0.01 * expected.abs() + 1.0e-12)
                    }
                })
                .collect::<Vec<_>>();
            let weighted_square = test_time
                .windows(2)
                .zip(errors.windows(2))
                .map(|(time, error)| {
                    (time[1] - time[0]) * 0.5 * (error[0] * error[0] + error[1] * error[1])
                })
                .sum::<Value>();
            (weighted_square / (test_time.last().unwrap() - test_time[0])).sqrt()
        }

        for node in ["2", "3"] {
            let rms = xyce_normalized_rms(
                &baseline_result.time,
                baseline_result
                    .try_voltage_waveform_named(node)
                    .expect("baseline node exists"),
                &continued.time,
                continued
                    .try_voltage_waveform_named(node)
                    .expect("continued node exists"),
            );
            assert!(
                rms <= 1.0,
                "BUG_1284 nonquiescent 5 ns restart exceeds xyce_verify tolerance at V({node}): RMS={rms:.17e}"
            );
        }
    }

    #[test]
    fn restart_reinstates_pending_dynamic_lossless_line_arrivals() {
        let netlist = Netlist::parse(
            "dynamic line arrivals across restart\n\
             V1 src 0 PULSE(0 1 1n 100p 100p 20n 40n)\n\
             RS src drive 50\n\
             CS drive 0 10p\n\
             T1 drive 0 out 0 Z0=50 TD=5n\n\
             RL out 0 100\n\
             .TRAN 250p 12n\n\
             .END\n",
        )
        .expect("dynamic-arrival deck parses");
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let (_, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                12.0e-9,
                0.25e-9,
                TransientStartupMode::OperatingPoint,
                &[2.0e-9],
                &crate::NoAbort,
            )
            .expect("dynamic-arrival checkpoint run solves");
        let checkpoint = &scheduled[0].checkpoint;
        assert!(
            !checkpoint.pending_tline_arrivals().is_empty(),
            "the RC-shaped launch must discover future arrivals not present in the authored source schedule"
        );
        let serialized = TransientCheckpoint::from_text(&checkpoint.to_text())
            .expect("pending arrivals survive serialization");
        assert_eq!(
            serialized.pending_tline_arrivals(),
            checkpoint.pending_tline_arrivals()
        );

        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &serialized, 12.0e-9, 0.25e-9, &crate::NoAbort)
            .expect("dynamic-arrival checkpoint resumes");
        for &arrival in serialized
            .pending_tline_arrivals()
            .iter()
            .filter(|&&arrival| arrival <= 12.0e-9)
        {
            assert!(
                resumed
                    .time
                    .binary_search_by(|time| time.total_cmp(&arrival))
                    .is_ok(),
                "resumed integration missed pending line arrival {arrival:.17e}s"
            );
        }
    }

    #[test]
    fn scheduled_checkpoints_share_the_transient_result_value_budget() {
        let netlist = Netlist::parse(
            "bounded scheduled checkpoints\n\
             V1 out 0 1\n\
             R1 out 0 1k\n\
             .TRAN 1n 50n\n\
             .END\n",
        )
        .expect("bounded checkpoint deck parses");
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = 500;
        let engine = Engine::new(config);
        let schedule = (0..50)
            .map(|index| index as Value * 1.0e-9)
            .collect::<Vec<_>>();
        let error = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                50.0e-9,
                1.0e-9,
                TransientStartupMode::OperatingPoint,
                &schedule,
                &crate::NoAbort,
            )
            .expect_err("aggregate checkpoint retention must obey the result-value budget");
        assert!(
            error.to_string().contains("result_values"),
            "unexpected resource diagnostic: {error}"
        );
    }

    #[test]
    fn independent_current_source_has_an_exact_transient_branch_waveform() {
        let netlist = Netlist::parse(
            "independent current source output\nI1 out 0 2m\nR1 out 0 1k\n.SAVE I(I1)\n.TRAN 1u 5u\n.END\n",
        )
        .expect("deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 5.0e-6, 1.0e-6)
            .expect("transient solves");
        let current = result
            .try_branch_current_waveform_named("I1")
            .expect("current-source branch waveform exists");
        assert_eq!(current.len(), result.time.len());
        assert!(
            current
                .iter()
                .all(|value| (*value - 2.0e-3).abs() <= 1.0e-15),
            "current-source waveform must preserve its exact source value: {current:?}"
        );
    }

    #[test]
    fn noop_transient_starts_independent_current_source_branch_at_zero() {
        let netlist = Netlist::parse(
            "NOOP independent current source output\n\
             I1 out 0 10\n\
             R1 out 0 1\n\
             .TRAN 1 2 NOOP\n\
             .END\n",
        )
        .expect("NOOP deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 2.0, 1.0)
            .expect("NOOP transient solves");
        let current = result
            .try_branch_current_waveform_named("I1")
            .expect("current-source branch waveform exists");
        assert!(
            current.len() >= 2,
            "NOOP transient must advance: {current:?}"
        );
        assert_eq!(current[0], 0.0, "NOOP t=0 lead current: {current:?}");
        assert_eq!(
            current[1], 10.0,
            "NOOP first-step lead current: {current:?}"
        );
    }

    #[test]
    fn transient_merit_rollback_restores_circuit_and_vbic_cache() {
        let mut circuit = crate::circuit::CircuitData::new();
        circuit.inductors.add("lcore".to_string(), 1, 0, 1, 2.0e-3);

        let mut charge_snapshot = BjtChargeSnapshot::default();
        charge_snapshot.branches[0].charge = 3.25;
        let rollback = TransientMeritRollback::Full {
            state: circuit.nonlinear_state_snapshot(),
            cached_vbic: vec![Some(charge_snapshot)],
        };

        circuit.inductors.inductances[0] = 7.0e-3;
        let mut vbic_snapshot_cache = vec![None];

        restore_transient_merit_rollback(&mut circuit, &mut vbic_snapshot_cache, &rollback);

        assert_eq!(circuit.inductors.inductances, vec![2.0e-3]);
        assert_eq!(
            vbic_snapshot_cache[0]
                .expect("VBIC charge snapshot should be restored")
                .branches[0]
                .charge,
            3.25
        );
    }

    #[test]
    fn transient_merit_rollback_uses_compact_classic_mos_state() {
        let mut circuit = crate::circuit::CircuitData::new();
        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "m1".to_string(),
            1,
            2,
            3,
            4,
        ));
        assert!(circuit.has_classic_mos_only_transient_nonlinearity());

        let first = [1.5, 2.0, 0.1, -0.2];
        circuit.mosfets.update_all(&first);
        circuit.mosfets.update_all(&first);
        let mut rollback = None;
        capture_transient_merit_rollback(&circuit, &[], true, &mut rollback);
        assert!(matches!(
            rollback,
            Some(TransientMeritRollback::ClassicMosOnly(ref states)) if states.len() == 1
        ));

        let checkpoint = [2.5, 3.0, -0.1, 0.25];
        circuit.mosfets.update_all(&checkpoint);
        capture_transient_merit_rollback(&circuit, &[], true, &mut rollback);
        let expected = circuit.mosfets.nonlinear_state_snapshot();

        circuit.mosfets.update_all(&[0.2, 0.4, 0.0, 0.0]);
        restore_transient_merit_rollback(
            &mut circuit,
            &mut [],
            rollback.as_ref().expect("classic MOS checkpoint exists"),
        );
        assert_eq!(circuit.mosfets.nonlinear_state_snapshot(), expected);
    }

    #[test]
    fn transient_fft_returns_typed_calibrated_spectra_in_source_order() {
        let netlist = Netlist::parse(
            "transient fft activation\n\
             V1 out 0 SIN(0 1 1k)\n\
             R1 out 0 1k\n\
             .save i(V1)\n\
             .tran 1u 1m\n\
             .fft v(out) np=128 format=unorm window=rect freq=2.1k fmin=1.3k fmax=4.1k\n\
             .fft {2*v(out)} np=128 window=hann\n\
             .end\n",
        )
        .expect("valid transient .FFT parses");

        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 1.0e-3, 1.0e-6)
            .expect("typed transient .FFT executes");
        assert_eq!(result.fft_results.len(), 2);
        let unnormalized = &result.fft_results[0];
        assert_eq!(unnormalized.output_name, "V(OUT)");
        assert_eq!(unnormalized.physical_type, "voltage");
        assert_eq!(unnormalized.point_count, 128);
        assert!(unnormalized.accurate_sampling);
        assert_eq!(unnormalized.bins.len(), 65);
        assert_eq!(unnormalized.format, crate::netlist::FftFormat::Unnormalized);
        assert_eq!(
            unnormalized.mode,
            crate::netlist::XyceFftMode::HspiceCompatible
        );
        assert_eq!(unnormalized.frequency_resolution, 1.0e3);
        assert_eq!(unnormalized.fundamental_bin, 2);
        assert_eq!(unnormalized.minimum_metric_bin, 1);
        assert_eq!(unnormalized.maximum_metric_bin, 4);
        assert!((unnormalized.bins[1].magnitude - 1.0).abs() < 2.0e-4);
        assert!((unnormalized.bins[1].phase_degrees + 90.0).abs() < 0.1);
        let authored_sample_time = unnormalized.start_time + 37.0 * unnormalized.sample_interval;
        assert!(
            result
                .time
                .iter()
                .any(|time| time.to_bits() == authored_sample_time.to_bits()),
            "FFT_ACCURATE default must make every uniform sample a solver stop"
        );

        let normalized_expression = &result.fft_results[1];
        assert_eq!(normalized_expression.output_name, "{2*v(out)}");
        assert_eq!(normalized_expression.physical_type, "parameter");
        assert_eq!(
            normalized_expression.format,
            crate::netlist::FftFormat::Normalized
        );
        let maximum = normalized_expression
            .bins
            .iter()
            .map(|bin| bin.magnitude)
            .fold(0.0, Value::max);
        assert!((maximum - 1.0).abs() < 1.0e-12);
        assert!(normalized_expression.coherent_gain > 0.49);
        assert!(normalized_expression.coherent_gain < 0.5);

        let compressed = Engine::new(SimulationConfig::default())
            .run_tran_compressed_with_startup_mode_and_abort(
                &netlist,
                1.0e-3,
                1.0e-6,
                crate::engine::TransientStartupMode::OperatingPoint,
                CompressionConfig::default(),
                &crate::NoAbort,
            )
            .expect("compressed transient retains pre-decimation FFT results");
        assert_eq!(compressed.post_results.fft, result.fft_results);
        let expanded = compressed
            .try_into_transient()
            .expect("well-formed compressed FFT result expands");
        assert_eq!(expanded.fft_results, result.fft_results);
    }

    #[test]
    fn transient_fft_mode_one_selects_periodic_windows_and_unorm_default() {
        let netlist = Netlist::parse(
            "spectre-compatible fft mode\n\
             V1 out 0 SIN(0 1 1k)\n\
             R1 out 0 1k\n\
             .options fft fft_mode=1 fft_accurate=0 fftout=1\n\
             .tran 1u 1m\n\
             .fft v(out) np=128 window=hann\n\
             .end\n",
        )
        .expect("FFT_MODE=1 transient deck parses");

        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 1.0e-3, 1.0e-6)
            .expect("FFT_MODE=1 transient executes");
        let spectrum = &result.fft_results[0];
        assert_eq!(
            spectrum.mode,
            crate::netlist::XyceFftMode::SpectreCompatible
        );
        assert!(!spectrum.accurate_sampling);
        assert_eq!(spectrum.format, crate::netlist::FftFormat::Unnormalized);
        assert!((spectrum.coherent_gain - 0.5).abs() < 1.0e-14);
        assert!((spectrum.bins[1].magnitude - 1.0).abs() < 2.0e-4);
        let metrics = spectrum
            .metrics
            .as_ref()
            .expect("FFTOUT=1 emits typed metrics");
        assert!((metrics.fundamental_magnitude - 1.0).abs() < 2.0e-4);
        assert!((metrics.thd_ratio - 0.5).abs() < 2.0e-4);
        assert!((metrics.sfdr_db - 20.0 * 2.0_f64.log10()).abs() < 1.0e-3);
        assert_eq!(metrics.sfdr_spur_bin, Some(2));
        assert_eq!(metrics.largest_harmonics.len(), 30);
        assert_eq!(metrics.largest_harmonics[0].bin, 1);
        assert_eq!(metrics.largest_harmonics[0].rank, 1);
    }

    #[test]
    fn transient_fft_preflights_window_and_resource_contracts() {
        let invalid_window = Netlist::parse(
            "invalid fft window\nV1 out 0 1\nR1 out 0 1k\n.tran 1u 1m\n.fft v(out) np=8 start=900u stop=800u\n.end\n",
        )
        .expect("typed invalid runtime window parses");
        let error = Engine::new(SimulationConfig::default())
            .run_tran(&invalid_window, 1.0e-3, 1.0e-6)
            .expect_err("reversed FFT windows fail before simulation");
        assert!(
            error
                .to_string()
                .contains("STOP must be finite and greater than START")
        );

        let cumulative = Netlist::parse(
            "cumulative fft limit\nV1 out 0 1\nR1 out 0 1k\n.tran 1u 1m\n.fft v(out) np=8\n.fft i(V1) np=8\n.end\n",
        )
        .expect("multiple bounded FFT directives parse");
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = 49;
        let error = Engine::new(config)
            .run_tran(&cumulative, 1.0e-3, 1.0e-6)
            .expect_err("FFT result preflight must account for all spectra cumulatively");
        assert!(matches!(error, SimulationError::ResourceLimit(_)));

        let constant = Netlist::parse(
            "constant fft metrics\nV1 out 0 1\nR1 out 0 1k\n.options fft fftout=1\n.tran 1u 1m\n.fft v(out) np=8\n.end\n",
        )
        .expect("constant FFT deck parses");
        let error = Engine::new(SimulationConfig::default())
            .run_tran(&constant, 1.0e-3, 1.0e-6)
            .expect_err("undefined constant-signal FFTOUT metrics fail closed");
        assert!(
            error
                .to_string()
                .contains("FFTOUT metrics require a finite first-harmonic magnitude")
        );
    }

    #[test]
    fn compressed_transient_enforces_interpolation_error_bound() {
        let time = (0..=1000)
            .map(|index| index as Value / 1000.0)
            .collect::<Vec<_>>();
        let voltage = time
            .iter()
            .map(|time| 1.0 - (-8.0 * time).exp())
            .collect::<Vec<_>>();
        let branch_current = time
            .iter()
            .map(|time| (11.0 * time).sin() * 2.5e-3)
            .collect::<Vec<_>>();
        let device_op = time
            .iter()
            .map(|time| 0.25 + 3.0 * time * time)
            .collect::<Vec<_>>();
        let store = time
            .iter()
            .map(|time| 100.0 + 15.0 * (5.0 * time).cos())
            .collect::<Vec<_>>();
        let step_sizes = (0..time.len())
            .map(|index| {
                if index == 0 {
                    0.0
                } else {
                    time[index] - time[index - 1]
                }
            })
            .collect::<Vec<_>>();
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: Some(vec![crate::CurrentImpulseTrace {
                derivatives: vec![crate::CurrentImpulseDerivative {
                    time: time[1],
                    order: 1,
                    coefficient: -2.5e-21,
                }],
                owner: crate::CurrentImpulseOwner::Branch {
                    branch_name: "VINPUT".into(),
                },
                complete: false,
                points: vec![
                    crate::CurrentImpulsePoint {
                        time: time[1],
                        charge_coulombs: -1.25e-12,
                    },
                    crate::CurrentImpulsePoint {
                        time: time[2],
                        charge_coulombs: Value::from_bits(1),
                    },
                ],
            }]),
            time: time.clone(),
            step_sizes: step_sizes.clone(),
            voltages: vec![voltage.clone()],
            branch_currents: vec![branch_current.clone()],
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: vec!["VINPUT".to_string()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: vec![crate::engine::TransientDeviceOpTrace {
                device_name: "M1".to_string(),
                parameter: "gm".to_string(),
                values: device_op.clone(),
            }],
            store_traces: vec![crate::engine::TransientStoreTrace {
                name: "YDEVICE!X1:STATE".to_string(),
                values: store.clone(),
            }],
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let config = CompressionConfig {
            abs_tol: 1e-6,
            rel_tol: 1e-3,
            enabled: true,
            maximum_retained_interval: 0.0,
        };
        let compressed = compress_for_test(&result, &config, &[], &NoAbort)
            .expect("well-formed waveform compresses");
        assert!(compressed.time.len() < time.len() / 4);
        assert_eq!(compressed.current_impulses, result.current_impulses);
        let expanded = compressed.clone().try_into_transient().unwrap();
        assert_eq!(expanded.current_impulses, result.current_impulses);
        let point = crate::analysis::transient::ObservedPoint {
            time: result.time[result.time.len() - 1],
            start: result.time[0],
            points: result.time.len(),
            row: crate::abort_signal::TransientRow::default(),
        };
        let live = result.observable_sample(point, &[], &[], &[], None);
        assert_eq!(live.current_impulses, result.current_impulses.as_deref());
        let mut malformed = compressed.clone();
        malformed.current_impulses.as_mut().unwrap()[0].owner =
            crate::CurrentImpulseOwner::Branch {
                branch_name: "missing".into(),
            };
        assert!(malformed.validate().is_err());
        assert!(malformed.try_into_transient().is_err());
        let mut no_impulses = result.clone();
        no_impulses.current_impulses = None;
        assert_eq!(
            Engine::transient_result_value_count(&result),
            Engine::transient_result_value_count(&no_impulses) + 9
        );
        compressed.validate().expect("compressed inventory aligns");
        assert_eq!(compressed.node_names(), result.node_names);
        assert_eq!(compressed.branch_names(), result.branch_names);
        assert_eq!(compressed.num_nodes(), result.num_nodes);
        assert_eq!(
            compressed.channels.len(),
            result.voltages.len()
                + result.branch_currents.len()
                + result.device_op_traces.len()
                + result.store_traces.len()
        );
        assert!(
            compressed
                .channels
                .iter()
                .all(|channel| channel.availability
                    == crate::engine::TransientChannelAvailability::Available)
        );
        for (&retained_time, &retained_step) in compressed.time.iter().zip(&compressed.step_sizes) {
            let original_index = time
                .binary_search_by(|candidate| candidate.total_cmp(&retained_time))
                .expect("retained time came from the source grid");
            assert_eq!(
                retained_step.to_bits(),
                step_sizes[original_index].to_bits()
            );
        }

        let assert_error_bound =
            |label: &str, original: &[Value], interpolate: &dyn Fn(Value) -> Option<Value>| {
                for (index, &sample_time) in time.iter().enumerate() {
                    let reconstructed = interpolate(sample_time).expect("interpolates");
                    let tolerance = config.abs_tol + config.rel_tol * original[index].abs();
                    assert!(
                        (reconstructed - original[index]).abs() <= tolerance * (1.0 + 1e-12),
                        "{label} sample {index}: reconstructed {reconstructed}, actual {}, tolerance {tolerance}",
                        original[index]
                    );
                }
            };
        assert_error_bound("voltage", &voltage, &|sample_time| {
            compressed.interpolate(0, sample_time)
        });
        assert_error_bound("branch current", &branch_current, &|sample_time| {
            compressed.interpolate_branch_current_named("vinput", sample_time)
        });
        assert_error_bound("device operating-point", &device_op, &|sample_time| {
            compressed.interpolate_device_op_named("m1", "GM", sample_time)
        });
        assert_error_bound("device store", &store, &|sample_time| {
            compressed.interpolate_store_named("ydevice!x1:state", sample_time)
        });

        let expanded = compressed
            .clone()
            .try_into_transient()
            .expect("checked expansion succeeds");
        assert_eq!(expanded.time, compressed.time);
        assert_eq!(expanded.step_sizes, compressed.step_sizes);
        assert_eq!(expanded.node_names, compressed.node_names());
        assert_eq!(expanded.branch_names, compressed.branch_names());
        assert_eq!(
            expanded.voltages[0],
            compressed
                .try_voltage_waveform(0)
                .expect("retained voltage channel is dense")
        );
        assert_eq!(
            expanded.branch_currents[0],
            compressed
                .try_branch_current_waveform_named("VINPUT")
                .expect("retained branch channel is dense")
        );
        assert_eq!(
            expanded.device_op_traces[0].values,
            compressed
                .try_device_op_waveform_named("M1", "gm")
                .expect("retained device channel is dense")
        );
        assert_eq!(
            expanded.store_traces[0].values,
            compressed
                .try_store_waveform_named("YDEVICE!X1:STATE")
                .expect("retained store channel is dense")
        );
        assert_eq!(expanded.fft_results, compressed.post_results.fft);
    }

    #[test]
    fn compressed_report_certifies_adversarial_final_grid() {
        let time = (0..=240)
            .map(|index| {
                let fraction = index as Value / 240.0;
                fraction * fraction
            })
            .collect::<Vec<_>>();
        let voltage = time
            .iter()
            .map(|&time| (1.0 - ((time - 0.25) / 0.0125).abs()).max(0.0))
            .collect::<Vec<_>>();
        let branch_current = time
            .iter()
            .map(|&time| 2.0e-3 * (-3.0 * time).exp() * (40.0 * std::f64::consts::PI * time).sin())
            .collect::<Vec<_>>();
        let device_observable = time
            .iter()
            .map(|&time| if time < 0.6 { -0.25 } else { 0.75 })
            .collect::<Vec<_>>();
        let device_store = time
            .iter()
            .map(|&time| 100.0 + 20.0 * time * time)
            .collect::<Vec<_>>();
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            step_sizes: std::iter::once(0.0)
                .chain(time.windows(2).map(|window| window[1] - window[0]))
                .collect(),
            time: time.clone(),
            voltages: vec![voltage.clone()],
            branch_currents: vec![branch_current.clone()],
            num_nodes: 1,
            node_names: vec!["pulse".to_string()],
            branch_names: vec!["VRING".to_string()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: vec![crate::engine::TransientDeviceOpTrace {
                device_name: "MSTEP".to_string(),
                parameter: "gm".to_string(),
                values: device_observable.clone(),
            }],
            store_traces: vec![crate::engine::TransientStoreTrace {
                name: "YDEVICE!STATE".to_string(),
                values: device_store.clone(),
            }],
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let config = CompressionConfig {
            abs_tol: 1.0e-5,
            rel_tol: 1.0e-3,
            enabled: true,
            maximum_retained_interval: 0.0,
        };
        let compressed = compress_for_test(&result, &config, &[], &NoAbort)
            .expect("adversarial analog waveforms compress");
        compressed
            .validate()
            .expect("compression report and retained inventory validate");
        assert!(compressed.time.len() < time.len());
        assert_eq!(
            compressed.compression_report.schema_version,
            crate::engine::TRANSIENT_COMPRESSION_REPORT_VERSION
        );
        assert_eq!(
            compressed.compression_report.applied_policy,
            (&config).into()
        );
        assert_eq!(compressed.compression_report.input_points, time.len());
        assert_eq!(
            compressed.compression_report.retained_points,
            compressed.time.len()
        );

        let signals = [
            (
                TransientCompressionSignal::voltage("pulse").unwrap(),
                voltage,
                time.iter()
                    .map(|&sample_time| compressed.interpolate(0, sample_time).unwrap())
                    .collect::<Vec<_>>(),
            ),
            (
                TransientCompressionSignal::branch_current("VRING").unwrap(),
                branch_current,
                time.iter()
                    .map(|&sample_time| {
                        compressed
                            .interpolate_branch_current_named("vring", sample_time)
                            .unwrap()
                    })
                    .collect::<Vec<_>>(),
            ),
            (
                TransientCompressionSignal::device_observable("MSTEP", "gm").unwrap(),
                device_observable,
                time.iter()
                    .map(|&sample_time| {
                        compressed
                            .interpolate_device_op_named("mstep", "GM", sample_time)
                            .unwrap()
                    })
                    .collect::<Vec<_>>(),
            ),
            (
                TransientCompressionSignal::device_store("YDEVICE!STATE").unwrap(),
                device_store,
                time.iter()
                    .map(|&sample_time| {
                        compressed
                            .interpolate_store_named("ydevice!state", sample_time)
                            .unwrap()
                    })
                    .collect::<Vec<_>>(),
            ),
        ];

        let mut expected: Option<TransientCompressionErrorObservation> = None;
        for (point, &sample_time) in time.iter().enumerate() {
            if compressed
                .time
                .binary_search_by(|candidate| candidate.total_cmp(&sample_time))
                .is_ok()
            {
                continue;
            }
            for (signal, original, reconstructed) in &signals {
                let absolute_error = (original[point] - reconstructed[point]).abs();
                let allowed_tolerance = config.abs_tol + config.rel_tol * original[point].abs();
                let tolerance_utilization = if allowed_tolerance > 0.0 {
                    absolute_error / allowed_tolerance
                } else {
                    0.0
                };
                assert!(
                    tolerance_utilization <= 1.0 + 64.0 * Value::EPSILON,
                    "{}:{} exceeded its tolerance at input sample {point}",
                    signal.kind.as_str(),
                    signal.canonical_name
                );
                let observation = TransientCompressionErrorObservation {
                    signal: signal.clone(),
                    input_sample_index: point,
                    time: sample_time,
                    actual_value: original[point],
                    absolute_error,
                    relative_error: (original[point] != 0.0)
                        .then(|| absolute_error / original[point].abs())
                        .filter(|error| error.is_finite()),
                    allowed_tolerance,
                    tolerance_utilization,
                };
                if expected.as_ref().is_none_or(|current| {
                    observation.tolerance_utilization > current.tolerance_utilization
                }) {
                    expected = Some(observation);
                }
            }
        }
        assert_eq!(compressed.compression_report.worst_observed, expected);
    }

    #[test]
    fn compressed_report_marks_disabled_storage_as_exact() {
        let time = vec![0.0, 0.1, 0.4, 1.0];
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: time.clone(),
            step_sizes: vec![0.0, 0.1, 0.3, 0.6],
            voltages: vec![vec![0.0, 1.0, -1.0, 0.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let config = CompressionConfig::none();
        let compressed = compress_for_test(&result, &config, &[], &NoAbort)
            .expect("disabled compression preserves every point");
        assert_eq!(compressed.time, time);
        assert_eq!(
            compressed.compression_report.applied_policy,
            (&config).into()
        );
        assert_eq!(compressed.compression_report.input_points, 4);
        assert_eq!(compressed.compression_report.retained_points, 4);
        assert_eq!(compressed.compression_report.worst_observed, None);
        compressed.validate().expect("exact report validates");
    }

    #[test]
    fn compression_certificate_uses_the_readers_interpolation_arithmetic() {
        // 3 / 10 differs from 3 * (1 / 10) in binary64. Subtracting
        // a nearby actual sample magnifies that difference in the error.
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 3.0, 10.0],
            step_sizes: vec![0.0, 3.0, 7.0],
            voltages: vec![vec![0.0, 0.300001, 1.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".into()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let config = CompressionConfig {
            enabled: true,
            abs_tol: 1e-5,
            rel_tol: 0.0,
            maximum_retained_interval: 0.0,
        };
        let compressed = compress_for_test(&result, &config, &[], &NoAbort).unwrap();
        assert_eq!(compressed.time, vec![0.0, 10.0]);
        let observed = compressed
            .compression_report
            .worst_observed
            .as_ref()
            .unwrap();
        assert_eq!(
            observed.absolute_error,
            (0.300001 - compressed.interpolate(0, 3.0).unwrap()).abs()
        );
        compressed.validate().unwrap();
    }

    #[test]
    fn compression_report_verification_observes_abort() {
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 0.5, 1.0],
            step_sizes: vec![0.0, 0.5, 0.5],
            voltages: vec![vec![0.0, 0.25, 1.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let channels =
            accepted_transient_channels(&result).expect("accepted channel inventory builds");
        let error = verify_compressed_transient_error(
            &result.time,
            &mut &result,
            &channels,
            &CompressionConfig::default(),
            &[0, 2],
            &crate::abort_signal::ImmediateAbort,
        )
        .expect_err("final-grid certificate verification must be cancellable");
        assert!(matches!(error, SimulationError::Aborted));
    }

    #[test]
    fn compressed_transient_retains_mandatory_output_points_exactly() {
        let time = vec![0.0, 0.5, 1.0, 1.5, 2.0];
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: time.clone(),
            step_sizes: vec![0.0, 0.5, 0.5, 0.5, 0.5],
            voltages: vec![time.iter().map(|time| 2.0 * time).collect()],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let config = CompressionConfig {
            abs_tol: 1.0,
            rel_tol: 1.0,
            enabled: true,
            maximum_retained_interval: 0.0,
        };
        let mandatory = [0.5, 1.5];
        let compressed = compress_for_test(&result, &config, &mandatory, &NoAbort)
            .expect("mandatory accepted output points survive compression");

        assert_eq!(compressed.time, [0.0, 0.5, 1.5, 2.0]);
        for output_time in mandatory {
            assert!(
                compressed
                    .time
                    .binary_search_by(|time| time.total_cmp(&output_time))
                    .is_ok()
            );
        }

        let error = compress_for_test(&result, &config, &[0.75], &NoAbort)
            .expect_err("a mandatory non-accepted point must never be approximated silently");
        assert!(
            error
                .to_string()
                .contains("not an exact accepted solver point")
        );
    }

    #[test]
    fn transient_compression_polls_abort_during_large_waveform_scans() {
        let time = (0..10_000).map(|index| index as Value).collect::<Vec<_>>();
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            step_sizes: std::iter::once(0.0)
                .chain(std::iter::repeat_n(1.0, time.len() - 1))
                .collect(),
            voltages: vec![time.clone()],
            time,
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let abort = crate::abort_signal::CountingAbort::new(2);
        let error = compress_for_test(
            &result,
            &CompressionConfig {
                abs_tol: 1.0e-12,
                rel_tol: 1.0e-12,
                enabled: true,
                maximum_retained_interval: 0.0,
            },
            &[],
            &abort,
        )
        .expect_err("compression must stop when cancellation becomes visible");

        assert!(matches!(error, SimulationError::Aborted));
        assert_eq!(
            abort.observed_at(),
            Some(3),
            "the long scan should observe cancellation at its second interior poll"
        );
        assert_eq!(
            abort.polls_after_abort(),
            0,
            "compression must return at the poll that reported cancellation"
        );
    }

    #[test]
    fn compressed_checkpoint_and_resume_preserve_exact_solver_state() {
        let netlist = Netlist::parse(
            "compressed checkpoint composition\n\
             V1 in 0 PULSE(0 1 10u 1u 1u 200u 500u)\n\
             R1 in out 1k\n\
             C1 out 0 100n\n\
             .TRAN 2u 1m\n\
             .END\n",
        )
        .expect("checkpoint-compression deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let compression = CompressionConfig {
            abs_tol: 1.0e-7,
            rel_tol: 1.0e-4,
            enabled: true,
            maximum_retained_interval: 20.0e-6,
        };

        let (first_full, first_checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, 500.0e-6, 2.0e-6, &crate::NoAbort)
            .expect("ordinary first segment solves");
        let (first_compressed, compressed_checkpoint) = engine
            .run_tran_checkpointed_compressed_with_startup_mode_and_abort(
                &netlist,
                500.0e-6,
                2.0e-6,
                Engine::inferred_transient_startup_mode(&netlist).unwrap(),
                compression.clone(),
                &NoAbort,
            )
            .expect("compressed first segment solves");
        assert_eq!(compressed_checkpoint, first_checkpoint);
        let first_checkpoint = first_checkpoint.into_checkpoint().unwrap();
        let compressed_checkpoint = compressed_checkpoint.into_checkpoint().unwrap();
        assert_eq!(first_compressed.input_points, first_full.time.len());
        for output_time in [0.0, 500.0e-6] {
            assert!(
                first_compressed
                    .time
                    .binary_search_by(|time| time.total_cmp(&output_time))
                    .is_ok(),
                "first segment discarded authored output time {output_time:.17e}"
            );
        }

        let (resumed_full, final_checkpoint) = engine
            .run_tran_resume_with_abort(
                &netlist,
                &first_checkpoint,
                1.0e-3,
                2.0e-6,
                &crate::NoAbort,
            )
            .expect("ordinary resumed segment solves");
        let (resumed_compressed, compressed_final_checkpoint) = engine
            .run_tran_resume_compressed_with_abort(
                &netlist,
                &compressed_checkpoint,
                1.0e-3,
                2.0e-6,
                compression,
                &NoAbort,
            )
            .expect("compressed resumed segment solves");
        assert_eq!(compressed_final_checkpoint, final_checkpoint);
        assert_eq!(resumed_compressed.input_points, resumed_full.time.len());
        for output_time in [500.0e-6, 1.0e-3] {
            assert!(
                resumed_compressed
                    .time
                    .binary_search_by(|time| time.total_cmp(&output_time))
                    .is_ok(),
                "resumed segment discarded authored output time {output_time:.17e}"
            );
        }

        let full_out = resumed_full
            .try_voltage_waveform_named("out")
            .expect("ordinary output exists");
        let final_time = *resumed_full
            .time
            .last()
            .expect("ordinary segment has samples");
        let output_index = resumed_compressed
            .node_names()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("compressed output name exists");
        let compressed_out = resumed_compressed
            .interpolate(output_index, final_time)
            .expect("compressed output interpolates at the final point");
        assert_eq!(
            compressed_out.to_bits(),
            full_out
                .last()
                .expect("ordinary output has samples")
                .to_bits()
        );
    }

    #[test]
    fn compressed_maximum_interval_splits_at_or_before_boundary() {
        let time = vec![0.0, 0.6, 1.01, 1.6];
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: time.clone(),
            step_sizes: vec![0.0, 0.6, 0.41, 0.59],
            voltages: vec![time.iter().map(|time| 2.0 * time).collect()],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let compressed = compress_for_test(
            &result,
            &CompressionConfig {
                abs_tol: 1.0,
                rel_tol: 1.0,
                enabled: true,
                maximum_retained_interval: 1.0,
            },
            &[],
            &NoAbort,
        )
        .expect("linear waveform compresses on the maximum-gap boundary");

        assert_eq!(compressed.time, [0.0, 0.6, 1.6]);
        assert!(
            compressed
                .time
                .windows(2)
                .all(|window| window[1] - window[0] <= 1.0)
        );
        let worst = compressed
            .compression_report
            .worst_observed
            .as_ref()
            .expect("a discarded exact-linear sample still has a zero-error observation");
        assert_eq!(worst.signal.kind.as_str(), "voltage");
        assert_eq!(worst.absolute_error, 0.0);
        assert_eq!(worst.tolerance_utilization, 0.0);
        compressed.validate().expect("maximum-gap report validates");
    }

    #[test]
    fn compression_rejects_an_unattainable_maximum_interval() {
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.5, 3.0],
            step_sizes: vec![0.0, 1.5, 1.5],
            voltages: vec![vec![0.0, 1.5, 3.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let error = compress_for_test(
            &result,
            &CompressionConfig {
                abs_tol: 1.0,
                rel_tol: 1.0,
                enabled: true,
                maximum_retained_interval: 1.0,
            },
            &[],
            &NoAbort,
        )
        .expect_err("compression cannot promise samples absent from the accepted grid");

        assert!(
            error.to_string().contains("cannot be guaranteed"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn locked_time_grid_preserves_picosecond_edges_at_large_times() {
        let grid = [
            0.0,
            4.5,
            4.500_000_000_007_75,
            4.500_000_000_01,
            4.500_000_000_01 + 2.0 * Value::EPSILON,
            f64::NAN,
        ];

        let normalized = Engine::normalized_locked_time_grid(&grid, 0.0);

        assert!(normalized.contains(&4.5));
        assert!(normalized.contains(&4.500_000_000_007_75));
        assert!(normalized.contains(&4.500_000_000_01));
        assert_eq!(
            normalized
                .iter()
                .filter(|&&time| (time - 4.500_000_000_01).abs() < 1.0e-14)
                .count(),
            1,
            "ulp-scale duplicates should still be folded: {normalized:?}"
        );
    }

    #[test]
    fn locked_time_grid_preserves_attosecond_edges_at_nanosecond_times() {
        let grid = [
            0.0,
            8.35111251e-9,
            8.35111585e-9,
            8.35111752e-9,
            8.35111752e-9 + Value::EPSILON * 8.35111752e-9,
        ];

        let normalized = Engine::normalized_locked_time_grid(&grid, 0.0);

        assert!(normalized.contains(&8.35111251e-9));
        assert!(normalized.contains(&8.35111585e-9));
        assert!(normalized.contains(&8.35111752e-9));
        assert_eq!(
            normalized
                .iter()
                .filter(|&&time| (time - 8.35111752e-9).abs() < 1.0e-22)
                .count(),
            1,
            "ulp-scale duplicates should still be folded: {normalized:?}"
        );
    }

    #[test]
    fn locked_grid_order_restart_is_scoped_to_xyce_replay() {
        let grid = [0.0, 1.0, 2.0, 2.5, 3.0];

        assert!(Engine::requires_locked_grid_order_restart(
            TimestepPolicy::Xyce,
            &grid,
            3,
            false
        ));
        assert!(!Engine::requires_locked_grid_order_restart(
            TimestepPolicy::Ngspice,
            &grid,
            3,
            false
        ));
        assert!(!Engine::requires_locked_grid_order_restart(
            TimestepPolicy::Xyce,
            &grid,
            3,
            true
        ));
    }

    #[test]
    fn ngspice_uic_replay_restarts_on_leaving_tstep_and_source_corners() {
        let netlist = Netlist::parse(
            "1 ns RC\nV1 1 0 PULSE(1 2 2n 1n 1n 10n 25n)\nR1 1 2 1k\n\
             C1 2 0 1p IC=0\n.tran 1n 10n 0 500p uic\n.end\n",
        )
        .expect("RC deck parses");
        // Prefix of ngspice-46's accepted grid, in ps. Its first print
        // interval ends at 1 ns and the source starts ramping at 2 ns.
        let ps = [
            0, 1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1000, 1050, 1150, 1350, 1675, 2000, 2050,
            2150,
        ];
        let grid = ps.map(|t| f64::from(t) * 1.0e-12);
        let result = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Ngspice,
            numerical_policy: Some(crate::config::NumericalPolicy::NGSPICE),
            integration_method: IntegrationMethod::Trapezoidal,
            locked_time_grid: Some(std::sync::Arc::new(grid.to_vec())),
            ..Default::default()
        })
        .run_tran(&netlist, 10.0e-9, 500.0e-12)
        .expect("transient runs");
        assert_eq!(result.time, grid);
        let node = result.node_names.iter().position(|n| n == "2").unwrap();
        let input = |t: i32| 1.0 + f64::from((t - 2000).max(0)) / 1000.0;
        let mut voltage = 0.0;
        for (i, pair) in ps.windows(2).enumerate() {
            let (from, to) = (pair[0], pair[1]);
            let h = f64::from(to - from) / 1000.0;
            // The RC equation uses backward Euler at startup and for the
            // one step after each corner. Incoming steps stay trapezoidal.
            voltage = if i < 2 || matches!(from, 1000 | 2000) {
                (voltage + h * input(to)) / (1.0 + h)
            } else {
                (voltage * (1.0 - h / 2.0) + h * (input(from) + input(to)) / 2.0) / (1.0 + h / 2.0)
            };
            let actual = result.voltages[node][i + 1];
            assert!(
                (actual - voltage).abs() < 1.0e-10,
                "{to} ps: {actual} vs {voltage}"
            );
        }
    }

    #[test]
    fn locked_time_grid_uses_internal_steps_between_targets() {
        let deck = "Xyce locked-grid internal-step RC\n\
                    V1 1 0 1\n\
                    R1 1 2 1K\n\
                    C1 2 0 1U\n\
                    .TRAN 1U 4U\n\
                    .END\n";
        let netlist = crate::Netlist::parse(deck).expect("deck parses");
        let grid = vec![0.0, 2.0e-6, 4.0e-6];
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            locked_time_grid: Some(std::sync::Arc::new(grid.clone())),
            ..Default::default()
        });

        let result = engine
            .run_tran(&netlist, 4.0e-6, 0.5e-6)
            .expect("transient runs");

        assert!(
            result.time.len() > grid.len(),
            "locked targets should retain bounded internal points: {:?}",
            result.time
        );
        for &target in &grid[1..] {
            assert!(
                result
                    .time
                    .iter()
                    .any(|&time| (time - target).abs() <= 1.0e-18),
                "missing locked target {target:.12e}: {:?}",
                result.time
            );
        }
        assert!(result.time.windows(2).all(|pair| pair[1] > pair[0]));
    }

    #[test]
    fn xyce_locked_gear12_promotes_only_after_order_two_ratio_passes() {
        let deck = "Xyce Gear12 locked-grid RC ramp\n\
                    VIN 1 0 PULSE(0 1 10U 1U 1U 80U)\n\
                    R1 1 2 1K\n\
                    C1 2 0 20N\n\
                    .TRAN 0.5U 11U\n\
                    .END\n";
        let netlist = crate::Netlist::parse(deck).expect("deck parses");
        let grid = vec![
            10.0e-6, 10.1e-6, 10.2e-6, 10.3e-6, 10.4e-6, 10.5e-6, 10.6e-6, 10.7e-6, 10.8e-6,
            10.9e-6, 11.0e-6,
        ];
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            integration_method: IntegrationMethod::Gear2,
            transient_initial_timestep: Some(0.5e-6),
            locked_time_grid: Some(std::sync::Arc::new(grid)),
            ..Default::default()
        });

        let result = engine
            .run_tran(&netlist, 11.0e-6, 0.5e-6)
            .expect("transient runs");
        let node2 = result
            .node_names
            .iter()
            .position(|name| name == "2")
            .expect("node 2 is present");
        let voltage_at = |time: Value| -> Value {
            let index = result
                .time
                .iter()
                .position(|sample| (*sample - time).abs() <= 1.0e-18)
                .unwrap_or_else(|| panic!("missing sample at {time:.12e}: {:?}", result.time));
            result.voltages[node2][index]
        };

        let alpha = 0.1e-6 / (1.0e3 * 20.0e-9);
        let backward_euler =
            |previous: Value, input: Value| (previous + alpha * input) / (1.0 + alpha);
        let bdf2 = |previous: Value, previous_previous: Value, input: Value| {
            (2.0 * previous - 0.5 * previous_previous + alpha * input) / (1.5 + alpha)
        };
        let v_10_1 = backward_euler(0.0, 0.1);
        let v_10_2 = backward_euler(v_10_1, 0.2);
        let v_10_3 = backward_euler(v_10_2, 0.3);
        let v_10_4 = backward_euler(v_10_3, 0.4);
        let v_10_5 = backward_euler(v_10_4, 0.5);
        let v_10_6 = bdf2(v_10_5, v_10_4, 0.6);

        assert!((voltage_at(10.1e-6) - v_10_1).abs() < 1.0e-14);
        assert!((voltage_at(10.2e-6) - v_10_2).abs() < 1.0e-14);
        assert!((voltage_at(10.3e-6) - v_10_3).abs() < 1.0e-14);
        assert!((voltage_at(10.4e-6) - v_10_4).abs() < 1.0e-14);
        assert!((voltage_at(10.5e-6) - v_10_5).abs() < 1.0e-14);
        assert!((voltage_at(10.6e-6) - v_10_6).abs() < 1.0e-14);
    }

    #[test]
    fn gear2_order_one_charge_companions_are_backward_euler() {
        let dt = 0.5;
        let capacitance = 2.0;
        let q_curr = 3.0;
        let q_prev = 2.0;
        let q_prev_prev = 0.5;
        let cq_prev = 0.25;

        let backward_euler = CompanionCoefficients::backward_euler();
        let gear_order_one = CompanionCoefficients::for_method(Engine::effective_companion_method(
            IntegrationMethod::Gear2,
            1,
        ));
        let gear_order_two = CompanionCoefficients::gear2();
        let backward_euler_geq = Engine::jfet_companion_geq(&backward_euler, capacitance, dt);
        let gear_order_one_geq = Engine::jfet_companion_geq(&gear_order_one, capacitance, dt);
        let gear_order_two_geq = Engine::jfet_companion_geq(&gear_order_two, capacitance, dt);
        assert_eq!(gear_order_one_geq, backward_euler_geq);
        assert_ne!(gear_order_two_geq, backward_euler_geq);

        let backward_euler_ccap = Engine::jfet_companion_ccap(
            &backward_euler,
            dt,
            q_curr,
            BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev,
            },
        );
        let gear_order_one_ccap = Engine::jfet_companion_ccap(
            &gear_order_one,
            dt,
            q_curr,
            BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev,
            },
        );
        let gear_order_two_ccap = Engine::jfet_companion_ccap(
            &gear_order_two,
            dt,
            q_curr,
            BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev,
            },
        );
        assert_eq!(gear_order_one_ccap, backward_euler_ccap);
        assert_ne!(gear_order_two_ccap, backward_euler_ccap);
    }

    #[test]
    fn unequal_step_gear2_nonlinear_charge_companion_uses_trial_coefficients() {
        let dt = 2.0;
        let previous_dt = 1.0;
        let coeff = CompanionCoefficients::gear2_variable_step(dt, previous_dt);
        let v_curr = 3.0;
        let q_curr = v_curr * v_curr;
        let q_prev = 4.0;
        let q_prev_prev = 1.0;
        let dq_dv = 2.0 * v_curr;

        let (geq, ieq, returned_q, cq) = nonlinear_charge_companion_terms(
            &coeff,
            dt,
            dq_dv,
            v_curr,
            q_curr,
            BranchChargeHistory {
                q_prev,
                q_prev_prev,
                cq_prev: 0.0,
            },
        );
        let expected_cq = (5.0 / 3.0 * q_curr - 3.0 * q_prev + 4.0 / 3.0 * q_prev_prev) / dt;
        let expected_geq = 5.0 / 3.0 * dq_dv / dt;

        assert!((cq - expected_cq).abs() <= 16.0 * Value::EPSILON);
        assert!((geq - expected_geq).abs() <= 16.0 * Value::EPSILON);
        assert!((ieq - (geq * v_curr - expected_cq)).abs() <= 16.0 * Value::EPSILON);
        assert_eq!(returned_q, q_curr);

        let fixed_step_cq = (1.5 * q_curr - 2.0 * q_prev + 0.5 * q_prev_prev) / dt;
        let comparison_scale = cq.abs().max(fixed_step_cq.abs()).max(1.0);
        assert!(
            (cq - fixed_step_cq).abs() > 128.0 * Value::EPSILON * comparison_scale,
            "unequal-step Gear2 must not silently reconstruct fixed-step BDF2"
        );
    }

    #[test]
    fn the_ngspice_timestep_policy_bounds_step_activity_on_bipolar_terminals_only() {
        let netlist = Netlist::parse(
            "activity terminals\nQ1 c b 0 QM\n.model QM NPN\nM1 d g 0 0 NM\n.model NM NMOS\n.end",
        )
        .expect("deck parses");
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("deck builds");
        let index = |name| circuit.get_node_by_name(name).expect("node exists") - 1;
        let excluded = vec![false; circuit.matrix_size()];
        let terminals = |policy| {
            let mut terminals =
                Engine::nonlinear_terminal_solution_indices(&circuit, &excluded, policy);
            terminals.sort_unstable();
            terminals
        };
        let mut bipolar = vec![index("c"), index("b")];
        bipolar.sort_unstable();
        assert_eq!(terminals(TimestepPolicy::Ngspice), bipolar);
        let mut every = vec![index("c"), index("b"), index("d"), index("g")];
        every.sort_unstable();
        assert_eq!(terminals(TimestepPolicy::Native), every);
    }

    /// The activity bound's terminals, sorted, for `policy`.
    fn activity_terminals(
        circuit: &crate::circuit::CircuitData,
        policy: TimestepPolicy,
    ) -> Vec<usize> {
        let excluded = vec![false; circuit.matrix_size()];
        let mut terminals = Engine::nonlinear_terminal_solution_indices(circuit, &excluded, policy);
        terminals.sort_unstable();
        terminals
    }

    fn solution_indices(circuit: &crate::circuit::CircuitData, nodes: &[&str]) -> Vec<usize> {
        let mut indices: Vec<usize> = nodes
            .iter()
            .map(|name| circuit.get_node_by_name(name).expect("node exists") - 1)
            .collect();
        indices.sort_unstable();
        indices
    }

    #[test]
    fn step_activity_watches_every_native_transistor_family() {
        // One instance of each family on nets of its own, and a diode, which
        // has no control terminal and stays out.
        let netlist = Netlist::parse(
            "every transistor family\n\
             Q1 qc qb qe QM\n.model QM NPN\n\
             M1 m1d m1g 0 0 NM1\n.model NM1 NMOS level=1\n\
             J1 jd jg 0 JM\n.model JM NJF\n\
             M3 m3d m3g 0 0 NM3\n.model NM3 NMOS level=49\n\
             M4 m4d m4g m4s m4b NM4\n.model NM4 NMOS level=54\n\
             M5 m5d m5g 0 m5e NM5\n.model NM5 NMOS level=55\n\
             M6 m6d m6g 0 m6e m6p NM6\n.model NM6 NMOS level=56\n\
             M7 m7d m7g 0 m7e NM7\n.model NM7 NMOS level=57\n\
             M9 m9d m9g 0 VDM\n.model VDM VDMOS nchan\n\
             D1 da dk DM\n.model DM D\n\
             R1 dk 0 1k\n.end",
        )
        .expect("deck parses");
        // LEVEL=55 is ngspice's BSIM3-SOI FD; the Best dialect runs it on EKV 2.6.
        let circuit =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice))
                .build_circuit(&netlist)
                .expect("deck builds");
        assert_eq!(circuit.bsim3v3.devices.len(), 1);
        assert_eq!(circuit.bsim4v8.devices.len(), 1);
        assert_eq!(circuit.b3soi_fd.devices.len(), 1);
        assert_eq!(circuit.b3soi.devices.len(), 1);
        assert_eq!(circuit.b3soi_pd.devices.len(), 1);
        assert_eq!(circuit.vdmoses.devices.len(), 1);

        let transistor_nets = solution_indices(
            &circuit,
            &[
                "qc", "qb", "qe", "m1d", "m1g", "jd", "jg", "m3d", "m3g", "m4d", "m4g", "m4s",
                "m4b", "m5d", "m5g", "m5e", "m6d", "m6g", "m6e", "m6p", "m7d", "m7g", "m7e", "m9d",
                "m9g",
            ],
        );
        assert_eq!(
            activity_terminals(&circuit, TimestepPolicy::Native),
            transistor_nets
        );
        assert_eq!(
            activity_terminals(&circuit, TimestepPolicy::Ngspice),
            solution_indices(&circuit, &["qc", "qb", "qe"])
        );
    }

    #[cfg(feature = "veriloga-model-r3-cmc")]
    #[test]
    fn step_activity_watches_generated_models_with_a_control_terminal() {
        // R3_CMC's control terminal makes it a transistor in this sense; its
        // thermal port is not a voltage and stays out.
        let netlist = Netlist::parse(
            "generated three-terminal model\nX1 a b c t r3_cmc\nR1 a 0 1k\nR2 b 0 1k\n\
             R3 c 0 1k\nR4 t 0 1meg\n.end",
        )
        .expect("deck parses");
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("deck builds");
        assert_eq!(circuit.generated_veriloga_devices().len(), 1);
        assert_eq!(
            activity_terminals(&circuit, TimestepPolicy::Native),
            solution_indices(&circuit, &["a", "b", "c"])
        );
        assert!(activity_terminals(&circuit, TimestepPolicy::Ngspice).is_empty());
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn step_activity_leaves_two_terminal_generated_models_out() {
        let netlist =
            Netlist::parse("generated diode\nX1 a k diode_cmc\nR1 a 0 1k\nR2 k 0 1k\n.end")
                .expect("deck parses");
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("deck builds");
        assert_eq!(circuit.generated_veriloga_devices().len(), 1);
        assert!(activity_terminals(&circuit, TimestepPolicy::Native).is_empty());
    }

    #[test]
    fn nonlinear_terminal_activity_limit_respects_voltage_lte_exclusions() {
        let mut circuit = crate::circuit::CircuitData::new();
        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "M1".to_string(),
            1,
            2,
            3,
            0,
        ));

        let accepted = [0.0, 0.0, 0.0];
        let gate_only_step = [0.0, 1.0, 0.0];
        let included = Engine::nonlinear_terminal_solution_indices(
            &circuit,
            &[false; 3],
            TimestepPolicy::Native,
        );
        assert_eq!(included, [0, 1, 2]);
        let limited = Engine::nonlinear_terminal_activity_limit(
            &included,
            &accepted,
            &gate_only_step,
            1.0e-9,
            0.4,
        )
        .expect("unexcluded gate motion should limit timestep");
        assert!((limited - 4.0e-10).abs() < 1.0e-18);

        let excluded_gate = [false, true, false];
        let included = Engine::nonlinear_terminal_solution_indices(
            &circuit,
            &excluded_gate,
            TimestepPolicy::Native,
        );
        assert_eq!(included, [0, 2]);
        assert!(
            Engine::nonlinear_terminal_activity_limit(
                &included,
                &accepted,
                &gate_only_step,
                1.0e-9,
                0.4,
            )
            .is_none(),
            "voltage-LTE-excluded ideal source nodes are not solved dynamics"
        );

        let drain_and_gate_step = [1.0, 1.0, 0.0];
        let limited = Engine::nonlinear_terminal_activity_limit(
            &included,
            &accepted,
            &drain_and_gate_step,
            1.0e-9,
            0.4,
        )
        .expect("unexcluded nonlinear terminal motion must still limit timestep");
        assert!((limited - 4.0e-10).abs() < 1.0e-18);
    }

    #[test]
    fn proactive_source_ramp_cap_matches_terminal_activity_contract() {
        let dt = 2.0e-9;
        let source_delta = 1.8;
        let limited = Engine::bias_transient_step_for_source_activity(
            dt,
            dt,
            false,
            SourceActivityDeltas {
                expected_source_delta: source_delta,
                interior_source_delta: source_delta,
                source_ramp_tracking_delta: crate::constants::DEVICE_ACTIVITY_STEP_BOUND,
            },
            StepBiasFloors {
                practical_min_dt: 1.0e-15,
                preferred_min_dt: 1.0e-12,
                recovery_cap_enabled: false,
                nonlinear_source_ramp_cap_enabled: true,
            },
        );
        let expected = dt * crate::constants::DEVICE_ACTIVITY_STEP_BOUND / source_delta;

        assert!((limited - expected).abs() < 1.0e-18);
        assert_eq!(
            Engine::bias_transient_step_for_source_activity(
                dt,
                dt,
                false,
                SourceActivityDeltas {
                    expected_source_delta: source_delta,
                    interior_source_delta: source_delta,
                    source_ramp_tracking_delta: crate::constants::DEVICE_ACTIVITY_STEP_BOUND
                },
                StepBiasFloors {
                    practical_min_dt: 1.0e-15,
                    preferred_min_dt: 1.0e-12,
                    recovery_cap_enabled: false,
                    nonlinear_source_ramp_cap_enabled: false
                }
            ),
            dt
        );
    }

    fn missing_pwl_path(name: &str) -> String {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "rspice-missing-{name}-{}-{unique}.csv",
                std::process::id()
            ))
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn scalar_line(name: &str) -> crate::device::TransmissionLine {
        crate::device::TransmissionLine::new(name.to_string(), 1, 0, 2, 0, 50.0, 1.0e-9)
    }

    #[test]
    fn transmission_source_ramp_cap_is_disabled_for_native_txl_and_ltra() {
        let circuit = crate::circuit::CircuitData::new();
        assert!(!Engine::should_enable_nonlinear_source_ramp_cap(
            &circuit, false
        ));
        assert!(Engine::should_enable_nonlinear_source_ramp_cap(
            &circuit, true
        ));

        let mut lossless_circuit = crate::circuit::CircuitData::new();
        lossless_circuit.tlines.push(scalar_line("TLOSSLESS"));
        assert!(Engine::should_enable_nonlinear_source_ramp_cap(
            &lossless_circuit,
            true
        ));

        let mut ltra_circuit = crate::circuit::CircuitData::new();
        let mut ltra_line = scalar_line("TLTRA");
        ltra_line.set_distributed_rlgc(0.25, 4.0, 0.0, 1.0, 1.0);
        ltra_circuit.tlines.push(ltra_line);
        assert!(!Engine::should_enable_nonlinear_source_ramp_cap(
            &ltra_circuit,
            true
        ));

        let mut txl_circuit = crate::circuit::CircuitData::new();
        let mut txl_line = scalar_line("TTXL");
        assert!(txl_line.enable_txl_runtime(DistributedRlgc {
            r: 12.45,
            l: 8.972e-9,
            g: 0.0,
            c: 0.468e-12,
            len: 16.0
        }));
        txl_circuit.tlines.push(txl_line);
        assert!(!Engine::should_enable_nonlinear_source_ramp_cap(
            &txl_circuit,
            true
        ));
    }

    #[test]
    fn conservative_ngspice_breakpoint_restart_is_capability_scoped() {
        let best = TimestepPolicy::Native;
        let empty = crate::circuit::CircuitData::new();
        assert!(!Engine::requires_conservative_ngspice_breakpoint_restart(
            &empty, best
        ));

        let mut delay_line = crate::circuit::CircuitData::new();
        delay_line.tlines.push(scalar_line("T1"));
        assert!(Engine::requires_conservative_ngspice_breakpoint_restart(
            &delay_line,
            best
        ));
        // The ngspice dialect restarts these as dctran.c does.
        assert!(!Engine::requires_conservative_ngspice_breakpoint_restart(
            &delay_line,
            TimestepPolicy::Ngspice
        ));

        let hfet = Netlist::parse(
            "HFET restart policy\nZ1 1 2 0 HM L=1u W=10u\n.model HM NHFET LEVEL=5\n.end",
        )
        .expect("HFET fixture parses");
        let hfet_circuit = Engine::default()
            .build_circuit(&hfet)
            .expect("HFET fixture builds");
        assert!(Engine::requires_conservative_ngspice_breakpoint_restart(
            &hfet_circuit,
            best
        ));
        assert!(!Engine::requires_conservative_ngspice_breakpoint_restart(
            &hfet_circuit,
            TimestepPolicy::Ngspice
        ));
        assert_eq!(
            Engine::source_ramp_tracking_delta(&hfet_circuit, 0.35, best),
            HFET_SOURCE_RAMP_TRACKING_DELTA
        );
        assert_eq!(
            Engine::source_ramp_tracking_delta(&hfet_circuit, 0.35, TimestepPolicy::Ngspice),
            0.35
        );

        let jfet = Netlist::parse("JFET restart policy\nJ1 1 2 0 JM\n.model JM NJF\n.end")
            .expect("JFET fixture parses");
        let jfet_circuit = Engine::default()
            .build_circuit(&jfet)
            .expect("JFET fixture builds");
        assert!(!Engine::requires_conservative_ngspice_breakpoint_restart(
            &jfet_circuit,
            best
        ));
        assert_eq!(
            Engine::source_ramp_tracking_delta(&jfet_circuit, 0.35, best),
            0.35
        );
    }

    #[test]
    fn core_startup_seeds_the_parallel_winding_without_erasing_a_load_current() {
        use crate::config::NumericalPolicy;
        let deck = Netlist::parse(
            "Parallel source and Core winding\n\
             Vdrive p 0 SIN(0 1 120)\nLp p 0 10\nLs s 0 100\nK1 Lp Ls 1 CM\n\
             .model CM CORE C=0.001\nRs s 0 100\n\
             Lparallel p 0 2u\nVbias b 0 5\nRbias b c 100\nLbias c 0 1m\n\
             .print tran V(p) V(s) I(Lp) I(Lbias)\n.end\n",
        )
        .unwrap();
        let engine = Engine::new(
            crate::SimulationConfig::default()
                .with_spice_dialect(SpiceDialect::Xyce)
                .with_numerical_policy(NumericalPolicy::NATIVE),
        );
        let trace = engine.run_tran(&deck, 1e-6, 1e-7).unwrap();
        let primary = trace.try_branch_current_waveform_named("LP").unwrap();
        let bias = trace.try_branch_current_waveform_named("LBIAS").unwrap();
        assert_eq!(primary[0], 0.);
        assert!((bias[0] - 0.05).abs() < 1e-12, "{}", bias[0]);
    }

    #[test]
    fn shared_core_preserves_turns_ratio_through_voltage_reversals() {
        use crate::config::NumericalPolicy;
        // A center-tapped ideal transformer shares its drive with a linear
        // transformer. Both secondaries have unequal loads. The turns ratio
        // and KCL at the three floating terminals fix all output voltages.
        let deck = Netlist::parse(
            "Center taps\nVdrive p 0 SIN(0 14 120)\n\
             L1 p 0 2u\nL2 a b 798u\nL3 b c 798u\nK1 L1 L2 L3 1\n\
             R1 a 0 100\nR2 b 0 100\nR3 c 0 1\n\
             L4 p 0 10\nL5 d e 100\nL6 e f 100\nK2 L4 L5 L6 1 CM\n\
             .model CM CORE C=0.001\nR4 d 0 100\nR5 e 0 100\nR6 f 0 1\n\
             .options TIMEINT RELTOL=1e-4\n.print tran V(p) V(d) V(e) V(f)\n.end\n",
        )
        .unwrap();
        let engine = Engine::new(
            crate::SimulationConfig::default()
                .with_spice_dialect(SpiceDialect::Xyce)
                .with_numerical_policy(NumericalPolicy::NATIVE),
        );
        let trace = engine.run_tran(&deck, 20e-3, 4e-4).unwrap();
        assert_eq!(trace.time.last().copied(), Some(20e-3));
        let voltage = |name| trace.try_voltage_waveform_named(name).unwrap();
        let (p, d, e, f) = (voltage("P"), voltage("D"), voltage("E"), voltage("F"));
        for (i, time) in trace.time.iter().enumerate() {
            let input = 14. * (std::f64::consts::TAU * 120. * time).sin();
            assert!((p[i] - input).abs() < 1e-10, "drive at {time}");
            assert!(
                (d[i] - e[i] - 10. * input).abs() < 1e-8,
                "upper winding at {time}"
            );
            assert!(
                (e[i] - f[i] - 10. * input).abs() < 1e-8,
                "lower winding at {time}"
            );
            assert!(((d[i] + e[i]) / 100. + f[i]).abs() < 1e-10, "KCL at {time}");
        }
    }

    #[test]
    fn numerical_policy_applies_shared_device_and_iteration_limits() {
        use crate::config::NumericalPolicy;
        for policy in [
            NumericalPolicy::NATIVE,
            NumericalPolicy::NGSPICE,
            NumericalPolicy::XYCE,
        ] {
            for (value, maximum) in [(0, 1.0), (1, 0.1)] {
                let deck = Netlist::parse(&format!(
                    "limits\nV1 in 0 PULSE(0 1 1 1 1 4 10)\nR1 in 0 1k\n.options TIMEINT USEDEVICEMAX={value}\n.options NONLIN-TRAN MAXSTEP=7\n.end\n"
                )).unwrap();
                let engine = Engine::new(SimulationConfig::default().with_numerical_policy(policy))
                    .resolved_for_netlist(&deck);
                let mut circuit = engine.build_circuit(&deck).unwrap();
                circuit.set_independent_source_context(
                    crate::circuit::SourceTimeBasis {
                        tstep: 0.01,
                        tstop: 10.0,
                    },
                    engine.source_rules(&deck),
                    engine.config.resource_limits,
                );
                assert_eq!(engine.config.resolved_transient_numerical_policy(), policy);
                assert_eq!(engine.transient_newton_iteration_budget(false), 7);
                assert_eq!(
                    DeviceStepLimits::new(&engine, &circuit).limit(&circuit, 0., 1.),
                    maximum
                );
            }
        }
    }

    #[test]
    fn transient_newton_iteration_budget_follows_nonlinear_policy_defaults() {
        // ngspice NIiter floors every Newton call to 100 iterations.
        let mut engine = Engine::default();
        assert_eq!(
            engine.transient_newton_iteration_budget(false),
            NGSPICE_NIITER_MIN_ITERATIONS
        );
        engine.config.transient_max_iterations = 250;
        assert_eq!(engine.transient_newton_iteration_budget(false), 250);
        assert_eq!(engine.transient_newton_iteration_budget(true), 128);

        engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
        engine.config.transient_nonlinear_max_iterations = None;
        assert_eq!(engine.transient_newton_iteration_budget(false), 20);
        engine.config.transient_nonlinear_max_iterations = Some(7);
        assert_eq!(engine.transient_newton_iteration_budget(false), 7);
    }

    #[test]
    fn transient_rejects_invalid_time_window() {
        let deck = "RC step\n\
                    V1 1 0 DC 1\n\
                    R1 1 2 1k\n\
                    C1 2 0 1u\n\
                    .end\n";
        let netlist = crate::Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default();

        for stop in [0.0, -1.0e-6, f64::NAN] {
            let err = engine
                .run_tran(&netlist, stop, 1.0e-6)
                .expect_err("invalid transient stop time must raise");
            assert!(
                err.to_string().contains("positive finite"),
                "unexpected error for stop={stop:?}: {err}"
            );
        }

        for max_step in [0.0, -1.0e-6, f64::INFINITY] {
            let err = engine
                .run_tran(&netlist, 1.0e-6, max_step)
                .expect_err("invalid transient max_step must raise");
            assert!(
                err.to_string().contains("positive finite"),
                "unexpected error for max_step={max_step:?}: {err}"
            );
        }
    }

    #[test]
    fn transient_rejects_missing_pwl_file_source() {
        let path = missing_pwl_path("tran");
        let deck = format!(
            "missing PWL file\n\
             V1 in 0 PWL FILE=\"{path}\"\n\
             R1 in 0 1k\n\
             .tran 1n 10n\n\
             .end\n"
        );
        let netlist = crate::Netlist::parse(&deck).expect("deck parses");
        let err = Engine::default()
            .run_tran(&netlist, 10.0e-9, 1.0e-9)
            .expect_err("missing PWL file must fail before transient solve");

        assert!(
            err.to_string().contains("failed to load PWL file"),
            "unexpected error: {err}"
        );
        assert!(err.to_string().contains(&path));
    }

    #[test]
    fn transient_behavioral_table_source_tracks_time() {
        let deck = "Behavioral TABLE(time) source\n\
                    B1 1 0 V={TABLE(time, 0, 1, 1n, 2)}\n\
                    R1 1 0 1k\n\
                    .end\n";
        let netlist = crate::Netlist::parse(deck).expect("deck parses");
        let result = Engine::default()
            .run_tran(&netlist, 1.0e-9, 1.0e-9)
            .expect("transient runs");

        let final_v = result.voltages[0]
            .last()
            .copied()
            .expect("node 1 has samples");
        assert!(
            (final_v - 2.0).abs() <= 1.0e-9,
            "behavioral TABLE source held {final_v:.12e} instead of tracking time"
        );
    }

    #[test]
    fn derived_current_accessors_retain_transient_device_waveforms() {
        for accessor in ["IR", "II", "IM", "IP", "IDB"] {
            let deck = format!(
                "selective derived-current capture\n\
                 V1 1 0 1\n\
                 R1 1 0 1k\n\
                 .TRAN 1n 2n\n\
                 .PRINT TRAN {accessor}(R1)\n\
                 .END\n"
            );
            let netlist = crate::Netlist::parse(&deck).expect("derived-current deck parses");
            assert!(!netlist.saves.keeps_everything());
            assert!(
                netlist
                    .output_requests
                    .iter()
                    .any(|request| request.selects_transient_device_current("R1"))
            );

            let result = Engine::default()
                .run_tran(&netlist, 2.0e-9, 1.0e-9)
                .expect("derived-current transient runs");
            let branch = result
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("R1"))
                .expect("R1 raw branch current retained");
            let waveform = &result.branch_currents[branch];
            assert_eq!(waveform.len(), result.time.len());
            let current = waveform.last().copied().expect("R1 has accepted samples");
            assert!(
                (current - 1.0e-3).abs() <= 1.0e-12,
                "{accessor} retained nonphysical R1 current {current:.12e}"
            );
        }
    }

    #[test]
    fn measure_retention_is_independent_of_print_for_lead_bsrc_currents() {
        let run = |print: bool| {
            let print = if print {
                ".PRINT TRAN {I(VS)-I(R1)} {I(B2)-I(R2)}\n"
            } else {
                ""
            };
            let source = format!(
                "measurement-owned BSRC lead-current retention\n\
                 VS 1 0 PWL(0 0 1n 1 2n 4)\n\
                 R1 0 1 1\n\
                 B2 2 0 V={{SQRT(V(1))}}\n\
                 R2 0 2 1\n\
                 .TRAN 1n 2n\n\
                 {print}\
                 .MEASURE TRAN max_source MAX {{ABS(I(VS)-I(R1))}}\n\
                 .MEASURE TRAN rms_source RMS {{I(VS)-I(R1)}}\n\
                 .MEASURE TRAN max_behavioral MAX {{ABS(I(B2)-I(R2))}}\n\
                 .MEASURE TRAN rms_behavioral RMS {{I(B2)-I(R2)}}\n\
                 .END\n"
            );
            let netlist = Netlist::parse_with_options(
                &source,
                crate::netlist::NetlistParseOptions {
                    expression_dialect: crate::config::ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .expect("lead-BSRC measurement deck parses");
            let result =
                Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
                    .run_tran(&netlist, 2.0e-9, 1.0e-9)
                    .expect("lead-BSRC measurement transient runs");
            let measurements = crate::analysis::evaluate_tran_measurements(&netlist, &result);
            (result, measurements)
        };

        let (with_print, with_print_measurements) = run(true);
        let (without_print, without_print_measurements) = run(false);
        assert_eq!(without_print.time, with_print.time);
        assert_eq!(without_print.node_names, with_print.node_names);
        assert_eq!(without_print.voltages, with_print.voltages);
        assert_eq!(without_print.branch_names, with_print.branch_names);
        assert_eq!(without_print.branch_currents, with_print.branch_currents);
        for branch in ["VS", "R1", "B2", "R2"] {
            let waveform = without_print
                .try_branch_current_waveform_named(branch)
                .unwrap_or_else(|| panic!("measurement did not retain {branch} current"));
            assert_eq!(waveform.len(), without_print.time.len());
        }
        assert_eq!(without_print_measurements.len(), 4);
        assert_eq!(
            without_print_measurements
                .iter()
                .map(|measurement| measurement.name.as_str())
                .collect::<Vec<_>>(),
            with_print_measurements
                .iter()
                .map(|measurement| measurement.name.as_str())
                .collect::<Vec<_>>()
        );
        for measurement in without_print_measurements {
            assert!(measurement.passed, "{measurement:?}");
            assert!(
                measurement.value.is_some_and(|value| value.abs() <= 1.0e-8),
                "{measurement:?}"
            );
        }
    }

    #[test]
    fn parsed_measure_statement_directly_retains_its_device_lead_trace() {
        let source = "measurement-owned device-lead retention\n\
                      VC 0 C 5\n\
                      VB 0 B 0.75\n\
                      VE 0 E 0\n\
                      VS 0 S 0\n\
                      Q1 C B E S QMOD\n\
                      .MODEL QMOD NPN LEVEL=1 IS=3e-14 BF=130 BR=1 \
                      RB=45 RBM=45 RC=2 RE=1 CJE=0 CJC=0 CJS=0 TF=0 TR=0\n\
                      .TRAN 0.5n 1n\n\
                      .MEASURE TRAN collector MAX {ABS(IC(Q1)-I(VC))}\n\
                      .END\n";
        let mut netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("device-lead measurement deck parses");

        // A frontend may insert or preserve the typed statement without the
        // parser's provenance sidecar. Capture planning must still derive its
        // dependencies from MeasureStatement itself.
        netlist
            .output_requests
            .retain(|request| request.directive != OutputDirectiveKind::Measure);
        assert!(netlist.output_requests.is_empty());
        assert!(Engine::should_record_transient_device_op_traces(&netlist));

        let result =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
                .run_tran(&netlist, 1.0e-9, 0.5e-9)
                .expect("device-lead measurement transient runs");
        let collector = result
            .try_device_op_waveform_named("Q1", "IC")
            .expect("IC(Q1) trace retained without PRINT/SAVE or output sidecar");
        assert_eq!(collector.len(), result.time.len());
        let measurements = crate::analysis::evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 1);
        assert!(measurements[0].passed, "{:?}", measurements[0]);
        assert!(
            measurements[0]
                .value
                .is_some_and(|value| value.abs() <= 1.0e-6),
            "{:?}",
            measurements[0]
        );
    }

    #[test]
    fn native_diode_measurement_retains_the_accepted_total_current() {
        let source = "measurement-owned native diode total current\n\
                      VD D 0 SIN(0 0.05 100MEG)\n\
                      D1 D 0 DMOD\n\
                      .MODEL DMOD D IS=1e-30 N=1 CJO=10p VJ=1 M=0.5 TT=0\n\
                      .TRAN 0.05n 2n\n\
                      .SAVE V(D)\n\
                      .MEASURE TRAN generic_peak MAX {ABS(I(D1))}\n\
                      .MEASURE TRAN accepted_peak MAX {ABS(ID(D1))}\n\
                      .END\n";
        let mut netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("native diode measurement deck parses");

        // Preserve only the authored SAVE sidecar. Neither current is owned
        // by PRINT/SAVE after the parser's MEASURE provenance is removed.
        netlist
            .output_requests
            .retain(|request| request.directive != OutputDirectiveKind::Measure);
        assert!(!netlist.saves.keeps_everything());
        assert!(
            !netlist
                .output_requests
                .iter()
                .any(|request| request.selects_transient_device_current("D1"))
        );
        assert!(Engine::should_record_transient_device_op_traces(&netlist));

        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let result = engine
            .run_tran(&netlist, 2.0e-9, 0.05e-9)
            .expect("native diode measurement transient runs");
        let generic = result
            .try_branch_current_waveform_named("D1")
            .expect("I(D1) retained solely for its measurement");
        let accepted = result
            .try_device_op_waveform_named("D1", "ID")
            .expect("ID(D1) retained solely for its measurement");
        let voltage = result
            .try_voltage_waveform_named("D")
            .expect("authored voltage SAVE is retained");
        assert_eq!(generic.len(), result.time.len());
        assert_eq!(accepted.len(), result.time.len());
        assert_eq!(voltage.len(), result.time.len());

        let circuit = engine
            .build_circuit(&netlist)
            .expect("native diode fixture circuit builds");
        let diode = circuit
            .diodes
            .devices
            .first()
            .expect("native diode fixture contains D1");
        let mut observed_dynamic_current = false;
        for (index, ((&generic_current, &accepted_current), &diode_voltage)) in
            generic.iter().zip(accepted).zip(voltage).enumerate()
        {
            assert_eq!(
                generic_current.to_bits(),
                accepted_current.to_bits(),
                "I(D1) diverged from accepted ID(D1) at row {index}"
            );
            let static_current = diode.stamped_conduction_current(diode_voltage);
            observed_dynamic_current |= (generic_current - static_current).abs() > 1.0e-8;
        }
        assert!(
            observed_dynamic_current,
            "fixture never exercised the diode's accepted dQ/dt current"
        );

        let measurements = crate::analysis::evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 2);
        assert!(measurements.iter().all(|measurement| measurement.passed));
        let generic_peak = measurements[0]
            .value
            .expect("generic diode-current measurement has a value");
        let accepted_peak = measurements[1]
            .value
            .expect("accepted diode-current measurement has a value");
        assert_eq!(generic_peak.to_bits(), accepted_peak.to_bits());
    }

    /// An explicitly configured `max_timestep` must cap the accepted step
    /// even when the caller passes a coarser per-run maximum (the CLI
    /// --max-step path resolves into the config, not the argument).
    #[test]
    fn configured_max_timestep_caps_accepted_steps() {
        let deck = "RC step\n\
                    V1 1 0 DC 1\n\
                    R1 1 2 1k\n\
                    C1 2 0 1u\n\
                    .end\n";
        let netlist = crate::Netlist::parse(deck).expect("deck parses");

        let config = crate::SimulationConfig {
            max_timestep: 2.0e-6,
            ..Default::default()
        };
        let engine = Engine::new(config);
        let result = engine
            .run_tran(&netlist, 100.0e-6, 20.0e-6)
            .expect("transient runs");

        let mut worst_dt: Value = 0.0;
        for pair in result.time.windows(2) {
            worst_dt = worst_dt.max(pair[1] - pair[0]);
        }
        assert!(
            worst_dt <= 2.0e-6 + 1e-12,
            "configured max_timestep ignored: worst accepted dt {worst_dt:.3e}"
        );

        // Default config: the caller-provided maximum governs unchanged.
        let default_engine = Engine::new(crate::SimulationConfig::default());
        let free = default_engine
            .run_tran(&netlist, 100.0e-6, 20.0e-6)
            .expect("transient runs");
        let mut free_worst: Value = 0.0;
        for pair in free.time.windows(2) {
            free_worst = free_worst.max(pair[1] - pair[0]);
        }
        assert!(
            free_worst > 2.0e-6,
            "default config must not silently cap the caller's max step (worst dt {free_worst:.3e})"
        );
    }

    #[test]
    fn numerical_policy_controls_rc_steps_independently_of_source_dialect() {
        use crate::config::NumericalPolicy;

        // Use exact binary pulse corners. On a decimal corner one source
        // convention can return a rounded ramp endpoint while another
        // returns the stated rail. Here even the driven node must match.
        let netlist = crate::Netlist::parse(
            "fixed source\nV1 in 0 PULSE(0 1 1 1 1 4 10)\nR1 in out 1k\nC1 out 0 1m\n.end\n",
        )
        .unwrap();
        let run = |dialect, numerical_policy| {
            Engine::new(crate::SimulationConfig {
                spice_dialect: dialect,
                numerical_policy,
                ..Default::default()
            })
            .run_tran(&netlist, 9.0, 0.5)
            .unwrap()
        };
        let dialects = [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ];
        for policy in [
            NumericalPolicy::NATIVE,
            NumericalPolicy::NGSPICE,
            NumericalPolicy::XYCE,
        ] {
            let baseline = run(SpiceDialect::BestAvailable, Some(policy));
            assert!(baseline.time.len() > 2);
            for source in dialects {
                let result = run(source, Some(policy));
                assert_eq!(result.time, baseline.time, "{source:?} {policy:?}");
                assert_eq!(
                    result.step_sizes, baseline.step_sizes,
                    "{source:?} {policy:?}"
                );
                assert_eq!(result.node_names, baseline.node_names);
                assert_eq!(result.voltages, baseline.voltages, "{source:?} {policy:?}");
            }
        }
    }

    #[test]
    fn numerical_policy_checkpoint_requires_same_effective_algorithms() {
        use crate::config::NumericalPolicy;
        let netlist = crate::Netlist::parse("resume\nV1 a 0 1\nR1 a 0 1k\n.end\n").unwrap();
        let (_, snapshot) = Engine::default()
            .run_tran_checkpointed_with_abort(&netlist, 0.4, 0.1, &crate::NoAbort)
            .unwrap();
        let checkpoint = snapshot.into_checkpoint().unwrap();
        let resume = |policy| {
            Engine::new(crate::SimulationConfig::default().with_numerical_policy(policy))
                .run_tran_resume_with_abort(&netlist, &checkpoint, 1.0, 0.1, &crate::NoAbort)
        };
        assert!(resume(NumericalPolicy::NATIVE).is_ok());
        assert!(resume(NumericalPolicy::NGSPICE).is_err());

        // Both requests opt into weighted corrections on this deck. A change
        // to the timestep controller still invalidates the checkpoint.
        let deck = crate::Netlist::parse(
            "resume\nV1 a 0 1\nR1 a 0 1k\n.options NONLIN-TRAN DELTAXTOL=0.15\n.end\n",
        )
        .unwrap();
        let (_, snapshot) = Engine::default()
            .run_tran_checkpointed_with_abort(&deck, 0.4, 0.1, &crate::NoAbort)
            .unwrap();
        let checkpoint = snapshot.into_checkpoint().unwrap();
        let explicit = Engine::new(
            crate::SimulationConfig::default().with_numerical_policy(NumericalPolicy::NATIVE),
        );
        assert!(
            explicit
                .run_tran_resume_with_abort(&deck, &checkpoint, 1.0, 0.1, &crate::NoAbort)
                .is_ok()
        );
        let changed = Engine::new(crate::SimulationConfig {
            transient_error_control: TransientErrorControl::NonlinearIterations,
            ..crate::SimulationConfig::default().with_numerical_policy(NumericalPolicy::NATIVE)
        });
        assert!(
            changed
                .run_tran_resume_with_abort(&deck, &checkpoint, 1.0, 0.1, &crate::NoAbort)
                .is_err()
        );
    }

    #[test]
    fn xyce_timeint_delmax_tightens_the_run_maximum() {
        let netlist =
            crate::Netlist::parse("TIMEINT DELMAX\nV1 1 0 1\nR1 1 2 1k\nC1 2 0 1u\n.end\n")
                .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            transient_timeint_max_timestep: Some(3.0e-6),
            ..Default::default()
        });
        let result = engine
            .run_tran(&netlist, 30.0e-6, 20.0e-6)
            .expect("transient runs");
        let worst_dt = result
            .time
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold(0.0, Value::max);
        assert!(
            worst_dt <= 3.0e-6 + 1.0e-15,
            "TIMEINT DELMAX ignored: worst accepted dt {worst_dt:.3e}"
        );
    }

    #[test]
    fn exact_one_millisecond_configured_maximum_is_not_treated_as_unset() {
        let netlist =
            crate::Netlist::parse("explicit 1ms maximum\nV1 1 0 1\nR1 1 2 1k\nC1 2 0 1u\n.end\n")
                .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig {
            max_timestep: 1.0e-3,
            ..Default::default()
        });
        let result = engine
            .run_tran(&netlist, 4.0e-3, 2.0e-3)
            .expect("transient runs");
        let worst_dt = result
            .time
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold(0.0, Value::max);
        assert!(
            worst_dt <= 1.0e-3 + 1.0e-15,
            "exactly 1 ms was mistaken for an unset sentinel: worst dt {worst_dt:.3e}"
        );
    }

    #[test]
    fn xyce_iteration_control_disables_postsolve_gmin_deformation() {
        assert!(allows_postsolve_gmin_rescue(false));
        assert!(!allows_postsolve_gmin_rescue(true));
    }

    #[test]
    fn xyce_iteration_rejections_preserve_order_and_maxord_one_blocks_promotion() {
        assert_eq!(xyce_rejected_attempt_order(true, 2, 1), 2);
        assert_eq!(xyce_rejected_attempt_order(false, 2, 1), 1);
        assert!(!xyce_allows_order_two(1));
        assert!(xyce_allows_order_two(2));

        let netlist = crate::Netlist::parse(
            "fixed order mode one\nV1 in 0 PULSE(0 1 0 1u 1u 4u 10u)\nR1 in out 1k\nC1 out 0 1n\n.end\n",
        )
        .expect("deck parses");
        Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            transient_error_control: TransientErrorControl::NonlinearIterations,
            transient_timeint_min_order: 1,
            transient_timeint_max_order: 1,
            ..Default::default()
        })
        .run_tran(&netlist, 30.0e-6, 5.0e-6)
        .expect("MAXORD=1 with ERROPTION=1 runs without an order-two trial");
    }

    #[test]
    fn xyce_minord_two_does_not_change_startup_resume_or_restart_order() {
        assert_eq!(xyce_startup_or_restart_order(1), 1);
        assert_eq!(
            xyce_startup_or_restart_order(2),
            1,
            "MINORD=2 must not change startup, resume, or breakpoint restart order"
        );
    }

    #[test]
    fn xyce_mode_zero_demotion_honors_minord_two() {
        assert_eq!(
            xyce_lte_recovery_order(1, 2),
            2,
            "ERROPTION=0 demotion must not go below MINORD=2"
        );
        assert_eq!(xyce_lte_recovery_order(2, 1), 2);
    }

    #[test]
    fn xyce_iteration_retry_is_exact_eighth_below_legacy_bjt_floor() {
        let rejected_dt = 8.0e-12;
        let exact_eighth = xyce_iteration_retry_timestep(rejected_dt, 1.0e-18, 1.0);
        assert_eq!(exact_eighth, 1.0e-12);

        let legacy_floor = Some(4.0e-12);
        let legacy_raised =
            Engine::apply_retry_timestep_floor(exact_eighth, legacy_floor, rejected_dt, 1.0);
        assert_eq!(legacy_raised, 4.0e-12);
        assert!(
            exact_eighth < legacy_raised,
            "mode-1 Newton/reversal retry must bypass the legacy BJT startup floor"
        );

        assert_eq!(
            xyce_iteration_retry_timestep(rejected_dt, 2.0e-12, 1.0),
            2.0e-12,
            "the controller hard machine minimum remains authoritative"
        );
    }

    #[test]
    fn xyce_minimum_breakpoint_steps_use_fixed_span_caps_and_final_horizon() {
        let netlist = crate::Netlist::parse(
            "fixed breakpoint spans\n\
             V1 1 0 1\n\
             R1 1 0 1k\n\
             .options timeint breakpoints=0.4\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            transient_min_steps_between_breakpoints: Some(10),
            ..Default::default()
        });
        let result = engine.run_tran(&netlist, 1.0, 1.0).expect("transient runs");

        let mut before_breakpoint = 0.0_f64;
        let mut after_breakpoint = 0.0_f64;
        for window in result.time.windows(2) {
            let dt = window[1] - window[0];
            if window[1] <= 0.4 + 1.0e-12 {
                before_breakpoint = before_breakpoint.max(dt);
            } else {
                after_breakpoint = after_breakpoint.max(dt);
            }
        }
        assert!(before_breakpoint <= 0.04 + 1.0e-12, "{before_breakpoint}");
        assert!(after_breakpoint <= 0.06 + 1.0e-12, "{after_breakpoint}");
        assert!(
            result
                .time
                .iter()
                .any(|time| (*time - 0.4).abs() <= 1.0e-12),
            "the authored breakpoint must be landed on exactly: {:?}",
            result.time
        );
    }

    #[test]
    fn xyce_errop_option_one_implicitly_activates_ten_final_span_steps() {
        let netlist =
            crate::Netlist::parse("implicit breakpoint span\nV1 1 0 1\nR1 1 0 1k\n.end\n")
                .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            transient_error_control: TransientErrorControl::NonlinearIterations,
            ..Default::default()
        });
        let result = engine.run_tran(&netlist, 1.0, 1.0).expect("transient runs");
        let worst_dt = result
            .time
            .windows(2)
            .map(|window| window[1] - window[0])
            .fold(0.0, Value::max);
        assert!(worst_dt <= 0.1 + 1.0e-12, "worst dt {worst_dt}");
    }

    #[test]
    fn xyce_errop_one_grid_is_independent_of_lte_and_charge_truncation_tolerances() {
        let netlist = crate::Netlist::parse(
            "mode-one LTE independence\nV1 in 0 PULSE(0 1 0 1u 1u 4u 10u)\nR1 in out 1k\nC1 out 0 1n\n.end\n",
        )
        .expect("RC deck parses");
        let base = crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            transient_error_control: TransientErrorControl::NonlinearIterations,
            transient_min_steps_between_breakpoints: Some(0),
            ..Default::default()
        };
        let tight = Engine::new(crate::SimulationConfig {
            transient_lte_reltol: Some(1.0e-14),
            transient_lte_abstol: Some(1.0e-18),
            transient_trtol: Some(1.0e-6),
            ..base.clone()
        })
        .run_tran(&netlist, 30.0e-6, 5.0e-6)
        .expect("tight-tolerance mode-one run succeeds");
        let loose = Engine::new(crate::SimulationConfig {
            transient_lte_reltol: Some(1.0),
            transient_lte_abstol: Some(1.0),
            transient_trtol: Some(1.0e6),
            ..base
        })
        .run_tran(&netlist, 30.0e-6, 5.0e-6)
        .expect("loose-tolerance mode-one run succeeds");

        assert_eq!(tight.time, loose.time);
        assert_eq!(tight.step_sizes, loose.step_sizes);
    }

    #[test]
    fn xyce_checkpoint_resume_reanchors_breakpoint_span_ceiling() {
        let netlist = crate::Netlist::parse(
            "checkpoint breakpoint span\nV1 1 0 1\nR1 1 0 1k\n.options timeint breakpoints=0.4\n.end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            transient_error_control: TransientErrorControl::NonlinearIterations,
            transient_min_steps_between_breakpoints: Some(10),
            ..Default::default()
        });
        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, 0.4, 1.0, &crate::NoAbort)
            .expect("checkpoint seam lands on the explicit breakpoint");
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        assert!((checkpoint.time - 0.4).abs() <= 1.0e-12);
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 1.0, 1.0, &crate::NoAbort)
            .expect("active span ceiling no longer refuses checkpoint resume");
        assert_eq!(resumed.time.first().copied(), Some(checkpoint.time));
        let worst_post_seam_dt = resumed
            .time
            .windows(2)
            .map(|window| window[1] - window[0])
            .fold(0.0, Value::max);
        assert!(
            worst_post_seam_dt <= 0.06 + 1.0e-12,
            "resume must anchor (1.0 - 0.4) / 10, got {worst_post_seam_dt}"
        );
    }

    #[test]
    fn xyce_default_errop_zero_preserves_the_existing_transient_trajectory() {
        let netlist = crate::Netlist::parse(
            "default ERROPTION\nV1 in 0 PULSE(0 1 0 1u 1u 4u 10u)\nR1 in out 1k\nC1 out 0 1n\n.end\n",
        )
        .expect("deck parses");
        let default = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        })
        .run_tran(&netlist, 30.0e-6, 5.0e-6)
        .expect("default Xyce transient runs");
        let explicit = Engine::new(crate::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            transient_error_control: TransientErrorControl::LocalTruncation,
            transient_min_steps_between_breakpoints: None,
            ..Default::default()
        })
        .run_tran(&netlist, 30.0e-6, 5.0e-6)
        .expect("explicit ERROPTION=0 transient runs");

        assert_eq!(default.time, explicit.time);
        assert_eq!(default.step_sizes, explicit.step_sizes);
        assert_eq!(default.voltages, explicit.voltages);
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn periodic_source_contract_binds_the_hdl_clock_for_dc_biased_circuits() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/mixed-corpus/c11-sc/deck/mx.pss.cir");
        let netlist = crate::Netlist::parse_file(&path).unwrap();
        let engine = Engine::default();
        assert!(engine.transient_source_names(&netlist).unwrap().is_empty());
        let clocks = engine.driven_pss_tone_sources(&netlist).unwrap();
        assert_eq!(clocks.len(), 1);
        assert!(clocks[0].eq_ignore_ascii_case("xclk"), "{clocks:?}");
        engine
            .validate_periodic_source_contract(&netlist, &["XCLK".into()], 1e6)
            .unwrap();
        for wrong in [
            vec![],
            vec!["vin".into()],
            vec!["xclk".into(), "xclk".into()],
        ] {
            assert!(
                engine
                    .validate_periodic_source_contract(&netlist, &wrong, 1e6)
                    .is_err()
            );
        }
    }

    #[test]
    fn periodic_source_contract_accepts_a_complete_commensurate_sin_and_pulse_set() {
        let netlist = crate::Netlist::parse(
            "periodic sources\nVLO lo 0 SIN(0 1 1k)\nVCLK clk 0 PULSE(0 1 0 1u 1u 200u 500u)\nR1 lo 0 1k\nR2 clk 0 1k\n.end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(crate::SimulationConfig::default());
        engine
            .validate_periodic_source_contract(
                &netlist,
                &["vclk".to_owned(), "VLO".to_owned()],
                1.0e3,
            )
            .expect("complete commensurate source set is valid");
    }

    #[test]
    fn periodic_source_contract_rejects_unknown_omitted_and_nonperiodic_sources() {
        let engine = Engine::new(crate::SimulationConfig::default());
        let two_sources = crate::Netlist::parse(
            "two sources\nV1 a 0 SIN(0 1 1k)\nV2 b 0 SIN(0 1 2k)\nR1 a 0 1k\nR2 b 0 1k\n.end\n",
        )
        .expect("deck parses");
        let unknown = engine
            .validate_periodic_source_contract(&two_sources, &["V3".to_owned()], 1.0e3)
            .expect_err("unknown source is rejected");
        assert!(unknown.to_string().contains("unknown independent source"));
        let omitted = engine
            .validate_periodic_source_contract(&two_sources, &["V1".to_owned()], 1.0e3)
            .expect_err("omitted driving source is rejected");
        assert!(omitted.to_string().contains("omitted: V2"));

        for waveform in ["EXP(0 1 1u 1u 2u 1u)", "PWL(0 0 1m 1)"] {
            let deck = format!("nonperiodic source\nV1 out 0 {waveform}\nR1 out 0 1k\n.end\n");
            let netlist = crate::Netlist::parse(&deck).expect("deck parses");
            let error = engine
                .validate_periodic_source_contract(&netlist, &["V1".to_owned()], 1.0e3)
                .expect_err("non-periodic waveform is rejected");
            assert!(
                error
                    .to_string()
                    .contains("source 'V1' is not certified periodic"),
                "{error}"
            );
        }
    }

    #[test]
    fn periodic_source_contract_rejects_an_incommensurate_frequency() {
        let netlist = crate::Netlist::parse(
            "incommensurate source\nV1 out 0 SIN(0 1 1.1k)\nR1 out 0 1k\n.end\n",
        )
        .expect("deck parses");
        let error = Engine::new(crate::SimulationConfig::default())
            .validate_periodic_source_contract(&netlist, &["V1".to_owned()], 1.0e3)
            .expect_err("incommensurate source is rejected");
        assert!(
            error
                .to_string()
                .contains("frequencies must be integer multiples")
        );
    }

    fn parse_solution_dependent_capacitor_deck(source: &str) -> Netlist {
        Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("solution-dependent capacitor deck parses")
    }

    #[test]
    fn passive_initial_conditions_resolve_per_instance() {
        for (expression_dialect, spice_dialect) in [
            (
                crate::config::ExpressionDialect::Ngspice,
                SpiceDialect::Ngspice,
            ),
            (crate::config::ExpressionDialect::Xyce, SpiceDialect::Xyce),
        ] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(spice_dialect));
            for nested in [false, true] {
                for (capacitance, field, multiplier, constant) in [
                    ("1", "{q}", 1.0, None),
                    ("1", "q", 1.0, None),
                    ("1", "- q", -1.0, None),
                    ("1", "+ q", 1.0, None),
                    ("1", "2*q", 2.0, None),
                    ("1", "{q} IC=0.5", 0.0, Some(0.5)),
                    ("1", "0.5 IC={q}", 1.0, None),
                    ("1", "{q} IC=-.25", 0.0, Some(-0.25)),
                    ("C={1+0*V(c)}", "{q}", 1.0, None),
                ] {
                    let body = format!(
                        "C1 c 0 {capacitance} IC={field}\nL1 l 0 1 IC={field}\nR1 c 0 1\nR2 l 0 1"
                    );
                    let source = if nested {
                        format!(
                            "Instance initial conditions\nX1 c1 l1 cell q=0.25\nX2 c2 l2 cell q=0.75\n.subckt cell c l q=9\n{body}\n.ends\n.end"
                        )
                    } else {
                        format!("Root initial conditions\n.param q=0.25\n{body}\n.end")
                    };
                    let netlist = Netlist::parse_with_options(
                        &source,
                        crate::netlist::NetlistParseOptions {
                            expression_dialect,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    let q = if nested {
                        &[0.25, 0.75][..]
                    } else {
                        &[0.25][..]
                    };
                    for (index, q) in q.iter().enumerate() {
                        let expected = constant.unwrap_or(q * multiplier);
                        assert_eq!(
                            circuit.capacitors.ic[index],
                            Some(expected),
                            "{spice_dialect:?}: {field}"
                        );
                        assert_eq!(circuit.inductors.ic[index], Some(expected));
                    }
                    let result = engine
                        .run_tran_with_startup_mode_and_abort(
                            &netlist,
                            1e-6,
                            1e-6,
                            TransientStartupMode::Uic,
                            &NoAbort,
                        )
                        .unwrap();
                    for (index, q) in q.iter().enumerate() {
                        let expected = constant.unwrap_or(q * multiplier);
                        let node = if nested {
                            format!("c{}", index + 1)
                        } else {
                            "c".into()
                        };
                        let branch = if nested {
                            format!("X{}.L1", index + 1)
                        } else {
                            "L1".into()
                        };
                        assert_eq!(
                            result.try_voltage_waveform_named(&node).unwrap()[0],
                            expected
                        );
                        assert_eq!(
                            result.try_branch_current_waveform_named(&branch).unwrap()[0],
                            expected
                        );
                    }
                }
            }
            // Xyce normalizes non-finite arithmetic results before an IC
            // consumer sees them; its finite sentinels remain valid scalars.
            for ic in ["{1e308*1e308}", "missing"] {
                if expression_dialect == crate::config::ExpressionDialect::Xyce && ic != "missing" {
                    continue;
                }
                assert!(
                    Netlist::parse_with_options(
                        &format!("Invalid IC\nC1 c 0 1 IC={ic}\n.end"),
                        crate::netlist::NetlistParseOptions {
                            expression_dialect,
                            ..Default::default()
                        },
                    )
                    .is_err(),
                    "{expression_dialect:?}: {ic}"
                );
            }
            for value in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                let mut netlist = Netlist::parse("Invalid constructed IC\nC1 c 0 1\n.end").unwrap();
                let crate::netlist::ElementKind::Capacitor {
                    initial_voltage, ..
                } = &mut netlist.elements[0].kind
                else {
                    unreachable!()
                };
                *initial_voltage = Some(value);
                let error = engine.build_circuit(&netlist).unwrap_err();
                assert!(
                    error.to_string().contains("IC requires a finite value"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn solution_dependent_capacitor_ic_obeys_xyce_and_ngspice_startup_semantics() {
        let non_ground = parse_solution_dependent_capacitor_deck(
            "solution-dependent capacitor IC dialect semantics\n\
             VBIAS bias 0 2\n\
             VCTRL ctrl 0 1\n\
             R1 out 0 1k\n\
             C1 out bias C={1n*(1+0.25*V(ctrl))} IC=0.25\n\
             .end\n",
        );
        let xyce = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let circuit = xyce
            .build_circuit(&non_ground)
            .expect("combined Xyce expression/IC capacitor builds");
        assert!(circuit.capacitors.value_expression(0).is_some());
        assert_eq!(circuit.capacitors.ic[0], Some(0.25));
        assert!(circuit.capacitors.ic_branch_indices[0].is_some());

        let xyce_result = xyce
            .run_tran_with_startup_mode_and_abort(
                &non_ground,
                1.0e-10,
                1.0e-10,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .expect("Xyce constrained startup solves");
        let out = xyce_result
            .try_voltage_waveform_named("out")
            .expect("out waveform exists")[0];
        let bias = xyce_result
            .try_voltage_waveform_named("bias")
            .expect("bias waveform exists")[0];
        assert!((out - bias - 0.25).abs() <= 32.0 * Value::EPSILON);

        let grounded = parse_solution_dependent_capacitor_deck(
            "solution-dependent capacitor native seed\n\
             VCTRL ctrl 0 1\n\
             R1 out 0 1k\n\
             C1 out 0 C={1n*(1+0.25*V(ctrl))} IC=0.25\n\
             .end\n",
        );
        for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let circuit = engine.build_circuit(&grounded).unwrap_or_else(|error| {
                panic!("combined {dialect:?} expression/IC capacitor must build: {error}")
            });
            assert!(circuit.capacitors.value_expression(0).is_some());
            assert_eq!(circuit.capacitors.ic[0], Some(0.25));
            assert!(circuit.capacitors.ic_branch_indices[0].is_none());

            let ordinary = engine
                .run_tran_with_startup_mode_and_abort(
                    &grounded,
                    1.0e-10,
                    1.0e-10,
                    TransientStartupMode::OperatingPoint,
                    &NoAbort,
                )
                .unwrap_or_else(|error| {
                    panic!("{dialect:?} operating-point startup must solve: {error}")
                });
            assert_eq!(
                ordinary
                    .try_voltage_waveform_named("out")
                    .expect("ordinary out waveform exists")[0]
                    .to_bits(),
                0.0_f64.to_bits(),
                "without UIC, {dialect:?} IC= must not become a DC voltage constraint"
            );
            let uic = engine
                .run_tran_with_startup_mode_and_abort(
                    &grounded,
                    1.0e-10,
                    1.0e-10,
                    TransientStartupMode::Uic,
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("{dialect:?} UIC startup must solve: {error}"));
            assert_eq!(
                uic.try_voltage_waveform_named("out")
                    .expect("UIC out waveform exists")[0]
                    .to_bits(),
                0.25_f64.to_bits(),
                "UIC must seed the {dialect:?} expression-valued capacitor terminal voltage exactly"
            );
        }
    }

    #[test]
    fn rejected_solution_dependent_ic_capacitor_trial_restores_accepted_state() {
        let netlist = parse_solution_dependent_capacitor_deck(
            "solution-dependent capacitor rollback\n\
             VCTRL ctrl 0 1\n\
             R1 out 0 1k\n\
             C1 out 0 C={1n*(1+V(ctrl))} IC=0.2\n\
             .end\n",
        );
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let mut accepted = vec![0.0; circuit.matrix_size()];
        let out = circuit.get_node_by_name("out").expect("out node");
        let ctrl = circuit.get_node_by_name("ctrl").expect("ctrl node");
        accepted[out - 1] = 0.2;
        accepted[ctrl - 1] = 1.0;
        circuit
            .capacitors
            .initialize_solution_dependent_from_dc(&accepted, 0.0);
        let accepted_states = circuit.capacitors.value_expression_states.clone();
        let accepted_effective = circuit.capacitors.effective_capacitances.clone();
        let snapshot = circuit.transient_trial_state_snapshot();

        let mut rejected = accepted.clone();
        rejected[out - 1] = -0.1;
        rejected[ctrl - 1] = 3.0;
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let num_nodes = circuit.num_nodes();
        circuit
            .capacitors
            .stamp_solution_dependent_transient_companion(
                &mut matrix,
                &mut rhs,
                &rejected,
                SolutionDependentCompanionStep {
                    time: 1.0e-9,
                    dt: 1.0e-9,
                    coeff: &CompanionCoefficients::backward_euler(),
                    num_nodes,
                },
            )
            .expect("rejected trial stamps");
        assert_ne!(
            circuit.capacitors.effective_capacitances, accepted_effective,
            "trial evaluation must exercise mutable expression state"
        );

        circuit.restore_nonlinear_state(snapshot);
        assert_eq!(circuit.capacitors.value_expression_states, accepted_states);
        assert_eq!(
            circuit.capacitors.effective_capacitances,
            accepted_effective
        );
    }

    #[test]
    fn solution_dependent_ic_capacitor_checkpoint_resume_is_bit_exact() {
        let netlist = parse_solution_dependent_capacitor_deck(
            "solution-dependent capacitor checkpoint\n\
             VDRV src 0 PULSE(0 1 0.25n 0.25n 0.25n 1n 2n)\n\
             VCTRL ctrl 0 PULSE(0 1 0.5n 0.25n 0.25n 0.75n 2n)\n\
             R1 src out 1k\n\
             C1 out 0 C={1p*(1+0.5*V(ctrl))} IC=0.2\n\
             .end\n",
        );
        let engine =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
        let (uninterrupted, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                4.0e-9,
                0.25e-9,
                TransientStartupMode::OperatingPoint,
                &[2.0e-9],
                &crate::NoAbort,
            )
            .expect("checkpointed trajectory solves");
        assert_eq!(scheduled.len(), 1);
        let checkpoint = TransientCheckpoint::from_text(&scheduled[0].checkpoint.to_text())
            .expect("solution-dependent capacitor checkpoint round-trips");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 4.0e-9, 0.25e-9, &crate::NoAbort)
            .expect("solution-dependent capacitor checkpoint resumes");
        let seam = uninterrupted
            .time
            .iter()
            .position(|time| time.to_bits() == checkpoint.time.to_bits())
            .expect("uninterrupted result contains checkpoint seam");
        assert_eq!(resumed.time, uninterrupted.time[seam..]);
        assert_eq!(resumed.step_sizes[0].to_bits(), 0.0_f64.to_bits());
        assert_eq!(
            resumed.step_sizes[1..],
            uninterrupted.step_sizes[seam + 1..]
        );
        for (resumed, uninterrupted) in resumed.voltages.iter().zip(&uninterrupted.voltages) {
            assert_eq!(resumed, &uninterrupted[seam..]);
        }
        for (resumed, uninterrupted) in resumed
            .branch_currents
            .iter()
            .zip(&uninterrupted.branch_currents)
        {
            assert_eq!(resumed, &uninterrupted[seam..]);
        }
    }
}

#[cfg(test)]
mod bus_retention_tests {
    use super::*;
    use crate::engine::DigitalBusSource;

    fn node_names() -> Vec<String> {
        ["DATA#3", "DATA#2", "DATA#1", "DATA#0", "clk"]
            .iter()
            .map(|name| (*name).to_string())
            .collect()
    }

    fn data_bus() -> DigitalBusDeclaration {
        DigitalBusDeclaration::new(
            "DATA",
            3,
            0,
            ["DATA#3", "DATA#2", "DATA#1", "DATA#0"]
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            DigitalBusSource::Schematic,
        )
        .expect("the fixture bus is well formed")
    }

    #[test]
    fn selecting_one_member_retains_every_member_of_its_bus() {
        let names = node_names();
        // `.SAVE DATA#1` names one conductor; the declaration widens it.
        let mut retained = vec![false, false, true, false, false];
        TransientCapturePlan::retain_declared_buses(&mut retained, &names, &[data_bus()], |_| {
            false
        });
        assert_eq!(retained, vec![true, true, true, true, false]);
    }

    #[test]
    fn selecting_the_bus_name_retains_every_member_although_it_names_no_node() {
        let names = node_names();
        let mut retained = vec![false; names.len()];
        TransientCapturePlan::retain_declared_buses(&mut retained, &names, &[data_bus()], |bus| {
            bus == "DATA"
        });
        assert_eq!(
            retained,
            vec![true, true, true, true, false],
            "no node is called DATA, so only the declaration can answer .SAVE DATA"
        );
    }

    #[test]
    fn an_unselected_bus_retains_nothing_and_a_non_member_is_untouched() {
        let names = node_names();
        // `.SAVE clk` selects a node that belongs to no bus.
        let mut retained = vec![false, false, false, false, true];
        TransientCapturePlan::retain_declared_buses(&mut retained, &names, &[data_bus()], |_| {
            false
        });
        assert_eq!(retained, vec![false, false, false, false, true]);
    }

    #[test]
    fn a_declaration_naming_a_node_the_circuit_does_not_have_is_refused_for_the_hook() {
        let names = node_names();
        assert_eq!(
            transient_sample_buses(&[data_bus()], &names),
            Ok(vec![TransientDigitalBus {
                name: "DATA".to_string(),
                msb: 3,
                lsb: 0,
                members: vec![1, 2, 3, 4],
            }]),
            "the hook keys by node id, one-based, in declaration order"
        );

        let ghost = DigitalBusDeclaration::new(
            "GHOST",
            1,
            0,
            vec!["nowhere#1".to_string(), "nowhere#0".to_string()],
            DigitalBusSource::Engine,
        )
        .expect("the fixture is well formed as a declaration");
        let error = transient_sample_buses(&[ghost], &names)
            .expect_err("a bus the hook cannot key must not be published");
        assert!(error.contains("GHOST"), "{error}");
        assert!(error.contains("nowhere#1"), "{error}");
    }
}
