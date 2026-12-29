//! Source and transmission-line breakpoint scheduling helpers.

use super::*;

/// The window breakpoints are scheduled over: the analysis stop time, the
/// step hint the deck asked for, source rules and timestep policy.
#[derive(Clone, Copy)]
pub(in crate::engine) struct BreakpointWindow {
    pub tstop: Value,
    pub tstep_hint: Value,
    /// How the run reads its sources, so breakpoints land on the edges the
    /// waveform produces.
    pub rules: crate::netlist::SourceRules,
    /// Scheduling policy only. Source defaults and edges follow `rules`.
    pub timestep: TimestepPolicy,
}

#[derive(Clone, Copy, Default)]
pub(in crate::engine) enum SourceBreakpointGeometry {
    #[default]
    Authored,
    PhysicalCorners,
    /// Original physical clocks, including activations omitted by a dialect's
    /// ordinary step controller. Used for exact events and to partition a
    /// waveform into affine segments for comparison root finding.
    ExactPhysicalEvents,
}

#[derive(Clone, Copy, Default)]
pub(super) struct SourceBreakpointContext {
    pub(super) basis: Option<crate::circuit::SourceTimeBasis>,
    pub(super) geometry: SourceBreakpointGeometry,
}

/// Clock extraction can feed either the ordinary tolerant controller or a
/// bounded exact event owner. The waveform geometry is shared.
pub(in crate::engine) trait SourceClockSink {
    /// Identify the owner before enumerating one independent waveform.
    fn begin_source(&mut self, _owner: source_events::PhysicalSourceOwner) {}
    fn insert_clock(&mut self, time: Value);
    fn clock_count(&self) -> usize;
    fn minimum_clock(&self) -> Value {
        0.0
    }
    fn add_in_range(&mut self, time: Value, stop: Value) {
        if time.is_finite() && time >= 0.0 && time <= stop {
            self.insert_clock(time);
        }
    }
}

impl SourceClockSink for BreakpointManager {
    fn insert_clock(&mut self, time: Value) {
        self.add(time);
    }
    fn clock_count(&self) -> usize {
        self.scheduled_len()
    }
}

/// Only native integration refines the clock tolerance. Exact event
/// lists, periodic meshes and reference timestep policies keep their rules.
struct SourceSchedule<'a> {
    manager: &'a mut BreakpointManager,
    native_stop: Option<Value>,
    adjacent: bool,
}

impl SourceClockSink for SourceSchedule<'_> {
    fn insert_clock(&mut self, time: Value) {
        if let Some(stop) = self.native_stop {
            self.adjacent |= self.manager.add_native_source_clock(time, stop);
        } else {
            self.manager.add(time);
        }
    }

    fn clock_count(&self) -> usize {
        self.manager.scheduled_len()
    }
}

/// Sparse incoming clocks for owners sharing a coalesced landing.
#[derive(Default)]
pub(in crate::engine) struct IncomingSources {
    pub(super) voltage: Vec<(usize, Value, Value)>,
    pub(super) current: Vec<(usize, Value, Value)>,
}

impl IncomingSources {
    pub(super) fn stored_values(&self) -> usize {
        self.voltage
            .len()
            .saturating_add(self.current.len())
            .saturating_mul(3)
    }
}

/// Only a schedule with sub-floor neighbours needs the original owner
/// of a removed clock. Recover those corners from the circuit snapshot.
struct CoalescedSources<'a> {
    targets: &'a [Value],
    range: (Value, Value),
    cursor: usize,
    owner: Option<source_events::PhysicalSourceOwner>,
    incoming: IncomingSources,
}

impl SourceClockSink for CoalescedSources<'_> {
    fn begin_source(&mut self, owner: source_events::PhysicalSourceOwner) {
        self.owner = Some(owner);
    }

    fn insert_clock(&mut self, time: Value) {
        if time < self.range.0 || time >= self.range.1 {
            return;
        }
        // Usually the next raw corner belongs to the same landing or
        // the next one. Seek only on a jump or a change of source.
        if self
            .targets
            .get(self.cursor)
            .is_some_and(|&clock| clock < time)
        {
            self.cursor += 1;
        }
        if self
            .targets
            .get(self.cursor)
            .is_none_or(|&clock| clock < time)
            || (self.cursor > 0 && self.targets[self.cursor - 1] >= time)
        {
            self.cursor = self.targets.partition_point(|&clock| clock < time);
        }
        let Some(&target) = self.targets.get(self.cursor).filter(|&&clock| clock > time) else {
            return;
        };
        use source_events::PhysicalSourceOwner::{Current, Voltage};
        let (clocks, index) = match self.owner {
            Some(Current(i)) => (&mut self.incoming.current, i),
            Some(Voltage(i)) => (&mut self.incoming.voltage, i),
            None => return,
        };
        if let Some((previous, at, clock)) = clocks.last_mut()
            && *previous == index
            && *at == target
        {
            *clock = clock.min(time);
        } else {
            clocks.push((index, target, time));
        }
    }

    fn clock_count(&self) -> usize {
        self.targets
            .len()
            .saturating_add(self.incoming.stored_values())
    }
}

/// Where dynamically scheduled breakpoints accumulate.
pub(super) struct DynamicBreakpointSink<'a> {
    pub pending_dynamic_breakpoints: &'a mut Vec<Value>,
}

/// Fit an adaptive model step without leaving an interval below the model's
/// integration floor before the next mandatory time. The persistent ceiling is
/// the user's maximum; the candidate ceiling also includes the current model
/// bound, which may change after acceptance. This does not accept a trial.
///
/// # A mandatory time closer than the floor
///
/// A device or HDL event can be scheduled closer to the accepted time than
/// `minimum`: a `` `timescale 1ps/1fs `` activation, a sub-picosecond delay
/// chained onto a crossing, a second event inside the breakpoint tolerance of
/// the first. The interval to it does not exist for the solver, so the step is
/// fitted at `minimum` and the event lands on the timepoint that step reaches
/// — its own scheduler keeps the exact time, and events inside that window
/// coalesce onto one analog point. `is_stop_time` keeps its established
/// refusal: a horizon the integration floor overshoots is a configuration the
/// caller has to see, not a discrete schedule to be folded.
///
/// # A mandatory time one floor away, measured by a subtraction that rounds
///
/// The mirror of that case, and the one a *run* of floor landings produces.
/// `engine::transient::landed_veriloga_event_time` lands such an event on the
/// floor grid `origin + k * minimum`, and two neighbouring points of that grid
/// round independently: the interval between them measures a couple of ulps
/// either side of `minimum`. A hair under is the case above. A hair over fits
/// on the ordinary arithmetic as long as `candidate_maximum` is wider than it —
/// but a module whose own `$bound_step` pins that bound at the floor leaves no
/// step that reaches the target at all, because one interval count falls an ulp
/// short of it and two overshoot it by a whole floor. The interval *is* the
/// floor, so it is taken as one step rather than refused; `proposed` and both
/// ceilings are otherwise respected exactly, and an interval genuinely wider
/// than the bound can take still refuses.
#[allow(clippy::too_many_arguments)]
pub(super) fn fit_model_interval(
    time: Value,
    target: Value,
    proposed: Value,
    minimum: Value,
    persistent_maximum: Value,
    candidate_maximum: Value,
    is_stop_time: bool,
) -> Result<Value, SimulationError> {
    let gap = target - time;
    let refuse = || {
        SimulationError::Circuit(format!(
            "cannot integrate to mandatory time {target:.16e}s from {time:.16e}s: \
         interval {gap:.16e}s cannot satisfy model minimum {minimum:.16e}s, \
         maximum {persistent_maximum:.16e}s and current bound {candidate_maximum:.16e}s"
        ))
    };
    if !time.is_finite()
        || !target.is_finite()
        || gap <= 0.0
        || !gap.is_finite()
        || !minimum.is_finite()
        || minimum <= 0.0
        || !persistent_maximum.is_finite()
        || persistent_maximum < minimum
        || !candidate_maximum.is_finite()
        || candidate_maximum < minimum
        || candidate_maximum > persistent_maximum
        || !proposed.is_finite()
        || proposed <= 0.0
    {
        return Err(refuse());
    }
    let roundoff = 64.0 * Value::EPSILON * time.abs().max(target.abs());
    // Retain the existing canonical-stop rule for accumulated floating-point
    // addition error. A distinct scheduled device event never uses this rule.
    if is_stop_time && gap < minimum && minimum - gap <= roundoff {
        return Ok(minimum);
    }
    if gap < minimum {
        if is_stop_time {
            return Err(refuse());
        }
        return Ok(minimum);
    }
    // Only one step fits. Subtracting two rounded absolute clocks can
    // measure a gap above the cap even though adding the capped interval
    // reaches the target exactly. Keep the capped integration interval.
    if gap > candidate_maximum && gap - minimum < minimum && time + candidate_maximum == target {
        return Ok(candidate_maximum);
    }
    // One floor, overshooting the bound by the ulps the grid rounds by. The
    // stop time is excluded because its own rules above and below already cover
    // both sides of the floor, and because `gap` there is the whole remaining
    // interval rather than a scheduled instant.
    if !is_stop_time && gap > candidate_maximum && gap - minimum <= roundoff {
        return Ok(gap);
    }
    if is_stop_time && candidate_maximum == minimum {
        let count = (gap / minimum).round();
        if count >= 1.0 && minimum.mul_add(-count, gap).abs() <= roundoff {
            return Ok(minimum);
        }
    }
    let mut requested = proposed.clamp(minimum, candidate_maximum).min(gap);
    if time + requested <= time {
        return Err(refuse());
    }
    // A regular grid can fall a few ulps short of an event. Reserving just
    // `minimum` for that remainder can amplify charge-subtraction roundoff
    // into a large current and seed trapezoidal ringing. Partition the gap
    // into two supported intervals before the floor reservation below. The
    // event retains its original clock and neither ceiling is widened.
    let tail = target - (time + requested);
    let half_gap = gap * 0.5;
    if tail > 0.0
        && tail <= roundoff
        && requested > roundoff
        && half_gap >= minimum
        && half_gap <= requested
    {
        requested = half_gap;
    }
    let mut min_count = (gap / persistent_maximum).ceil().max(1.0);
    // Division can round down to an integer although that many maximum steps
    // fall just short of the event. Count the remaining interval exactly.
    if persistent_maximum.mul_add(-min_count, gap) > 0.0 {
        min_count += 1.0;
    }
    let max_count = (gap / minimum).floor();
    if min_count > max_count {
        return Err(refuse());
    }
    let mut count = (gap / requested).ceil().clamp(min_count, max_count);
    // A distant horizon cannot resolve one candidate in its interval count.
    // Preserve ordinary adaptive behavior and re-evaluate at the next point.
    if count > 4_503_599_627_370_496.0 {
        return Ok(requested);
    }
    // Division may round a quotient just below an integer up to it. FMA
    // retains the remaining interval when that subtraction is near the floor.
    if minimum.mul_add(1.0 - count, gap) < minimum && count > min_count {
        count -= 1.0;
    }
    let lower = persistent_maximum.mul_add(1.0 - count, gap).max(minimum);
    let upper = minimum
        .mul_add(1.0 - count, gap)
        .min(candidate_maximum)
        .min(gap);
    if lower > upper {
        return Err(refuse());
    }
    let mut dt = requested.clamp(lower, upper);
    if dt == gap {
        return Ok(dt);
    }
    // The accepted absolute timestamp is rounded separately from dt. Leave a
    // representable supported interval on its far side as well.
    let next = time + dt;
    if !next.is_finite() || next <= time {
        return Err(refuse());
    }
    if target - next < minimum {
        let earlier = (target - minimum).next_down() - time;
        if earlier >= lower && earlier <= upper {
            dt = earlier;
        } else if gap <= candidate_maximum {
            dt = gap;
        } else {
            return Err(refuse());
        }
    }
    Ok(dt)
}

/// Only ideal branch equations can fix an input before Newton runs. Looking
/// these up by *both* terminals also works for an ungrounded V(p,n), without
/// assuming either terminal's common mode. Series resistance, nonlinear and
/// dynamic controlled sources do not give such an equation at their outputs.
#[derive(Clone, Copy)]
enum VoltageDrive {
    Independent(usize),
    Gain(usize, usize, Value),
}

#[derive(Default)]
struct VoltageDrives {
    pairs: std::collections::HashMap<(usize, usize), VoltageDrive>,
}

impl VoltageDrives {
    fn waveform(mut spec: &crate::netlist::SourceSpec) -> &crate::netlist::SourceSpec {
        use crate::netlist::SourceSpec;
        while let SourceSpec::DcTransient { transient, .. }
        | SourceSpec::AcTransient { transient, .. }
        | SourceSpec::DcAcTransient { transient, .. }
        | SourceSpec::Distortion {
            inner: transient, ..
        } = spec
        {
            spec = transient;
        }
        spec
    }

    fn new(circuit: &crate::circuit::CircuitData, abort: &dyn AbortSignal) -> Option<Self> {
        use crate::netlist::SourceSpec;
        let mut drives = Self::default();
        let sources = &circuit.voltage_sources;
        for (i, spec) in sources.source_specs.iter().enumerate() {
            if i.is_multiple_of(256) && abort.is_aborted() {
                return None;
            }
            if spec.as_ref().map(Self::waveform).is_none_or(|s| {
                matches!(s, SourceSpec::Pwl { .. } | SourceSpec::Pulse { .. })
                    || (matches!(s, SourceSpec::PwlFile { .. })
                        && sources.pwl_snapshot(i).file.is_some())
                    || s.is_constant_in_transient()
            }) {
                drives.pairs.insert(
                    (sources.node_pos[i], sources.node_neg[i]),
                    VoltageDrive::Independent(i),
                );
            }
        }
        let vcvs = &circuit.vcvs;
        for i in 0..vcvs.len() {
            if i.is_multiple_of(256) && abort.is_aborted() {
                return None;
            }
            drives.pairs.insert(
                (vcvs.node_pos[i], vcvs.node_neg[i]),
                VoltageDrive::Gain(vcvs.ctrl_pos[i], vcvs.ctrl_neg[i], vcvs.gains[i]),
            );
        }
        Some(drives)
    }

    /// Follow only static E-source gains. Limit work even on a cycle or
    /// a reconvergent fanout. An unresolved path remains timestep-dependent.
    fn resolve(
        &self,
        pos: usize,
        neg: usize,
        weight: Value,
        remaining: &mut usize,
        out: &mut Vec<(usize, u64)>,
    ) -> Option<()> {
        *remaining = remaining.checked_sub(1)?;
        if pos == neg || weight == 0.0 {
            return Some(());
        }
        if !weight.is_finite() {
            return None;
        }
        let (drive, weight) = if let Some(&drive) = self.pairs.get(&(pos, neg)) {
            (drive, weight)
        } else if let Some(&drive) = self.pairs.get(&(neg, pos)) {
            (drive, -weight)
        } else if pos != 0 && neg != 0 {
            self.resolve(pos, 0, weight, remaining, out)?;
            return self.resolve(neg, 0, -weight, remaining, out);
        } else {
            return None;
        };
        match drive {
            VoltageDrive::Independent(i) => out.push((i, weight.to_bits())),
            VoltageDrive::Gain(p, n, gain) => {
                return self.resolve(p, n, weight * gain, remaining, out);
            }
        }
        Some(())
    }

    fn expression(&self, terms: &[(usize, Value)]) -> Option<Vec<(usize, u64)>> {
        let mut out = Vec::new();
        let mut remaining = 64;
        if let [(p, a), (n, b)] = terms
            && *a == -*b
        {
            self.resolve(p + 1, n + 1, *a, &mut remaining, &mut out)?;
        } else {
            for &(node, weight) in terms {
                self.resolve(node + 1, 0, weight, &mut remaining, &mut out)?;
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

impl Engine {
    #[inline]
    pub(super) fn max_expected_source_delta(
        circuit: &crate::circuit::CircuitData,
        t0: Value,
        t1: Value,
    ) -> Value {
        circuit
            .voltage_sources
            .max_expected_delta(t0, t1)
            .max(circuit.current_sources.max_expected_delta(t0, t1))
    }

    #[inline]
    pub(super) fn startup_source_activity_delta_for_retry_floor(
        circuit: &crate::circuit::CircuitData,
        time: Value,
        attempted_dt: Value,
        tstop: Value,
        initial_timestep: Value,
        preferred_min_timestep: Value,
    ) -> Value {
        let retry_floor = initial_timestep.min(preferred_min_timestep);
        let activity_horizon = if retry_floor.is_finite() && retry_floor > 0.0 {
            attempted_dt.max(retry_floor)
        } else {
            attempted_dt
        };
        let remaining = (tstop - time).max(0.0);
        let activity_horizon = activity_horizon.min(remaining);

        if activity_horizon.is_finite() && activity_horizon > 0.0 {
            Self::max_expected_source_delta(
                circuit,
                time,
                canonical_transient_step_time(time, activity_horizon, tstop),
            )
        } else {
            Self::max_expected_source_delta(
                circuit,
                time,
                canonical_transient_step_time(time, attempted_dt, tstop),
            )
        }
    }

    #[inline]
    pub(super) fn add_breakpoint_if_in_range(
        breakpoints: &mut BreakpointManager,
        time: Value,
        tstop: Value,
    ) {
        if time.is_finite() && time >= 0.0 && time <= tstop {
            breakpoints.add(time);
        }
    }

    fn add_source_clock_if_in_range(clocks: &mut impl SourceClockSink, time: Value, stop: Value) {
        clocks.add_in_range(time, stop);
    }

    /// Replace the runtime breakpoint list with what the event-driven devices
    /// now ask for.
    ///
    /// Include HDL and code-model queues in adaptive step limiting and history
    /// restarts. An activation that reaches no analog output, and a code
    /// model's temporary request, are landings without a restart
    /// ([`BreakpointManager::replace_landings`]). The stepper separately
    /// retains the exact earliest HDL/shared XSPICE event target: this
    /// manager's coalescing tolerance must not move an activation or consume a
    /// nearby, distinct timer.
    /// A circuit with no mixed module contributes no additional HDL events.
    ///
    /// `read_step_completions` asks each mixed module for the completion of a
    /// step a value its analog block reads took at the accepted point. A
    /// resumed run passes `false`: its checkpoint holds the completions the
    /// interrupted run asked for there, and a module rebuilt from it cannot
    /// tell a sampled-and-held input's new sample, which asks for none, from
    /// an edge.
    ///
    /// Every request is keyed as a coupled run keys its outputs
    /// ([`crate::circuit::CircuitData::breakpoint_request_key`]), from
    /// `accepted_time`, the point the requests were made at.
    pub(super) fn collect_xspice_runtime_breakpoints(
        circuit: &mut crate::circuit::CircuitData,
        breakpoints: &mut BreakpointManager,
        accepted_time: Value,
        (tstop, max_step): (Value, Value),
        read_step_completions: bool,
    ) -> Result<(), crate::engine::SimulationError> {
        // The HDL entry below is the first activation the analog side can
        // see, which the wheel finds by running ahead of this point.
        circuit.run_hdl_ahead(super::hdl_reach(accepted_time, tstop, max_step))?;
        let key = circuit.breakpoint_request_key(accepted_time);
        let mut runtime_breakpoints = Vec::new();
        let mut landings = Vec::new();
        // Each lane's own next activation, not the earliest of the two: this
        // list carries both so that neither is hidden behind the other, and it
        // is where an uncoupled code-model queue reaches the stepper at all.
        if let Some(event_time) = circuit
            .next_xspice_activation()
            .map(crate::circuit::Activation::seconds)
            && event_time.is_finite()
            && event_time >= 0.0
            && event_time <= tstop
        {
            if circuit.next_xspice_activation_is_landing() {
                landings.push(event_time);
            } else {
                runtime_breakpoints.push(event_time);
            }
        }
        if let Some(event_time) = circuit
            .next_hdl_activation()?
            .map(crate::circuit::Activation::seconds)
            && event_time.is_finite()
            && event_time >= 0.0
            && event_time <= tstop
        {
            if circuit.next_hdl_activation_is_landing() {
                landings.push(event_time);
            } else {
                runtime_breakpoints.push(event_time);
            }
        }
        let mut edge_completions = Vec::new();
        // Every request, the ones past the stop time included: a checkpoint
        // taken here carries those still ahead of it.
        let mut model_requests = Vec::new();
        let mut model_landings = Vec::new();
        circuit.drain_xspice_requested_breakpoints(
            |time| {
                let time = key(time);
                model_requests.push(time);
                if time.is_finite() && time >= 0.0 && time <= tstop {
                    runtime_breakpoints.push(time);
                }
            },
            |time| edge_completions.push(key(time)),
            |time| {
                let time = key(time);
                model_landings.push(time);
                if time.is_finite() && time >= 0.0 && time <= tstop {
                    landings.push(time);
                }
            },
        );
        // A discrete value a mixed module's analog block read at its left
        // limit completes its step as a D/A edge does.
        #[cfg(feature = "veriloga")]
        if read_step_completions {
            let event_steps = circuit.veriloga_event_step_completions();
            for time in circuit
                .mixed_read_step_completions()
                .chain(event_steps)
                .map(key)
            {
                if time.is_finite() && time >= 0.0 && time <= tstop {
                    runtime_breakpoints.push(time);
                    edge_completions.push(time);
                }
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = read_step_completions;
        breakpoints.replace_runtime_breakpoints(runtime_breakpoints);
        breakpoints.replace_edge_completions(edge_completions);
        breakpoints.replace_model_requests(model_requests);
        breakpoints.replace_model_landings(model_landings);
        breakpoints.replace_landings(landings);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn add_source_spec_breakpoints(
        breakpoints: &mut BreakpointManager,
        spec: &crate::netlist::SourceSpec,
        window: BreakpointWindow,
    ) {
        Self::add_source_spec_breakpoints_with_pwl(
            breakpoints,
            spec,
            crate::circuit::PwlSnapshot::default(),
            window,
            SourceBreakpointContext::default(),
            &crate::abort_signal::NoAbort,
            usize::MAX,
        )
        .expect("unbounded non-cancellable breakpoint collection cannot fail");
    }

    pub(super) fn add_source_spec_breakpoints_with_pwl(
        breakpoints: &mut impl SourceClockSink,
        spec: &crate::netlist::SourceSpec,
        pwl_waveform: crate::circuit::PwlSnapshot<'_>,
        window: BreakpointWindow,
        context: SourceBreakpointContext,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
    ) -> Result<(), crate::engine::SimulationError> {
        let BreakpointWindow {
            tstop,
            tstep_hint,
            rules,
            timestep,
        } = window;
        let defaults = context
            .basis
            .unwrap_or(crate::circuit::SourceTimeBasis::new(tstep_hint, tstop));
        let exact = matches!(
            context.geometry,
            SourceBreakpointGeometry::ExactPhysicalEvents
        );
        // A PWL table steps at TD only where the dialect holds it at 0 until
        // then; elsewhere TD only shifts its knots.
        let pwl_steps_at_delay =
            crate::circuit::VoltageSources::pwl_is_zero_before_delay(rules.dialect);
        use crate::netlist::SourceSpec;

        match spec {
            SourceSpec::Distortion { inner, .. } => {
                Self::add_source_spec_breakpoints_with_pwl(
                    breakpoints,
                    inner,
                    pwl_waveform,
                    window,
                    context,
                    abort,
                    max_points,
                )?;
            }
            SourceSpec::RfPort { inner, .. } => {
                Self::add_source_spec_breakpoints_with_pwl(
                    breakpoints,
                    inner,
                    pwl_waveform,
                    window,
                    context,
                    abort,
                    max_points,
                )?;
            }
            // TRNOISE breakpoints come from its expanded PWL sample train;
            // the unexpanded spec itself schedules none.
            SourceSpec::Dc(_)
            | SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::TrNoise { .. }
            | SourceSpec::TrRandom { .. } => {}
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::add_source_spec_breakpoints_with_pwl(
                    breakpoints,
                    transient,
                    pwl_waveform,
                    window,
                    context,
                    abort,
                    max_points,
                )?;
            }
            // Every pulse holds V1 before TD. Equal levels have no edges,
            // including a QSPICE pulse with an explicit nonpositive NP.
            SourceSpec::Pulse { v1, v2, .. } if v1 == v2 => {}
            SourceSpec::Pulse {
                pulse_count,
                timing_rule,
                ..
            } => {
                // Use the same card and analysis defaults as waveform evaluation.
                let (td, tr, tf, pw, per) =
                    crate::circuit::VoltageSources::resolve_source_pulse_timing_with_defaults(
                        spec,
                        defaults.tstep.max(1e-18),
                        defaults.tstop.max(1e-18),
                        rules,
                    )
                    .expect("PULSE source");

                if crate::circuit::VoltageSources::pulse_holds_v2(spec) {
                    Self::add_source_clock_if_in_range(breakpoints, td, tstop);
                    Self::add_source_clock_if_in_range(breakpoints, td + tr, tstop);
                    return Self::check_source_breakpoint_collection(
                        breakpoints,
                        abort,
                        max_points,
                    );
                }
                let per_valid = per.is_finite() && per > 0.0;
                // Xyce applies its modulo path for every nonzero period.  A
                // negative period maps every nonnegative simulation time to a
                // nonpositive local time, so PulseData remains at V1 and has
                // no physical source edges to schedule.
                if (exact || rules.dialect == SpiceDialect::Xyce) && per.is_finite() && per < 0.0 {
                    return Self::check_source_breakpoint_collection(
                        breakpoints,
                        abort,
                        max_points,
                    );
                }
                let edge_offsets = [0.0, tr, tr + pw, tr + pw + tf];
                let minimum_offset = edge_offsets
                    .iter()
                    .copied()
                    .fold(Value::INFINITY, Value::min);
                let maximum_offset = edge_offsets
                    .iter()
                    .copied()
                    .fold(Value::NEG_INFINITY, Value::max);
                // A bounded train produces no edges past its final period, so
                // scheduling them would force timesteps at times where the
                // waveform is flat.
                let (first_cycle_start, train_end) =
                    crate::circuit::VoltageSources::pulse_event_bounds(
                        td,
                        per,
                        maximum_offset,
                        *pulse_count,
                        *timing_rule,
                    );
                let last_relevant_start = (tstop - minimum_offset).min(train_end);
                let mut previous_cycle_start = None;
                if per_valid && last_relevant_start.is_finite() {
                    Self::check_periodic_source_schedule(
                        crate::numerics::source_cycle_position(
                            last_relevant_start,
                            first_cycle_start,
                            per,
                        ),
                        edge_offsets.len(),
                        max_points,
                    )?;
                }

                // Test each computed cycle time directly instead of deriving
                // a floating count. Decimal inputs can make
                // floor((last-first)/PER) one too small even when the final
                // fused cycle start is representably inside the interval.
                let mut cycle_start = first_cycle_start;
                for cycle in 0usize.. {
                    if cycle % 1024 == 0 {
                        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
                    }
                    if !cycle_start.is_finite() {
                        return Err(crate::engine::SimulationError::Circuit(format!(
                            "transient PULSE source-event cycle {cycle} is not finite"
                        )));
                    }
                    if !last_relevant_start.is_finite() || cycle_start > last_relevant_start {
                        break;
                    }
                    if let Some(previous) = previous_cycle_start
                        && cycle_start <= previous
                    {
                        return Err(crate::engine::SimulationError::Circuit(format!(
                            "transient PULSE period {per:.17e} cannot advance an exactly representable source-event schedule near {previous:.17e}"
                        )));
                    }
                    previous_cycle_start = Some(cycle_start);
                    let clocks = crate::circuit::VoltageSources::repeated_pulse_clocks(
                        [td, tr, tf, pw, per],
                        cycle as Value,
                        cycle_start,
                    );
                    // The reset is independently projected. Adding PER
                    // to a rounded start can land a clock past it.
                    let reset = if per_valid {
                        per.mul_add(cycle as Value + 1.0, first_cycle_start)
                    } else {
                        Value::INFINITY
                    };
                    for (offset, clock) in edge_offsets.into_iter().zip(clocks) {
                        if (per_valid && offset > per) || clock > reset || clock > train_end {
                            continue;
                        }
                        Self::add_source_clock_if_in_range(breakpoints, clock, tstop);
                    }
                    // A positive-infinite reset is past the finite
                    // horizon, not an invalid in-window cycle start.
                    if !per_valid || reset > last_relevant_start {
                        break;
                    }
                    cycle_start = reset;
                }
                // A fractional NP can stop midway through a ramp or
                // plateau. Every schedule must land on that cutoff.
                Self::add_source_clock_if_in_range(breakpoints, train_end, tstop);
            }
            SourceSpec::Sin {
                delay,
                frequency,
                cycles,
                timing_rule,
                ..
            } => {
                // Xyce 7.10 SinData inherits SourceData's no-op breakpoint
                // implementation.  Its delay remains part of the waveform,
                // but it is not registered with StepErrorControl.
                if exact || timestep != TimestepPolicy::Xyce {
                    Self::add_source_clock_if_in_range(breakpoints, *delay, tstop);
                }
                // A SIN limited to NCYCLES bends where its last cycle ends.
                let frequency = crate::circuit::VoltageSources::resolve_sin_frequency_with_dialect(
                    *frequency,
                    defaults.tstep,
                    defaults.tstop,
                    rules,
                );
                if let Some(duration) = crate::circuit::VoltageSources::sin_burst_duration(
                    *cycles,
                    frequency,
                    *timing_rule,
                ) && duration > 0.0
                {
                    Self::add_source_clock_if_in_range(breakpoints, *delay + duration, tstop);
                }
            }
            // The tones start together at the delay, where a SIN does.
            SourceSpec::MultiTone(source) => {
                if exact || timestep != TimestepPolicy::Xyce {
                    Self::add_source_clock_if_in_range(breakpoints, source.delay, tstop);
                }
            }
            SourceSpec::Pwl {
                points,
                delay,
                repeat_from,
            } => {
                if pwl_steps_at_delay && !points.is_empty() {
                    Self::add_source_clock_if_in_range(breakpoints, *delay, tstop);
                }
                let repeat_from = Self::active_pwl_repeat(
                    *repeat_from,
                    points.iter().copied(),
                    |end| end + *delay <= tstop,
                    abort,
                )?;
                let times = crate::numerics::pwl_event_points(
                    points.iter().copied(),
                    matches!(
                        context.geometry,
                        SourceBreakpointGeometry::Authored
                            | SourceBreakpointGeometry::ExactPhysicalEvents
                    ),
                )
                .map(|(time, _)| time + *delay);
                Self::add_repeating_pwl_breakpoints(
                    breakpoints,
                    times,
                    points.first().zip(points.last()).and_then(|(first, last)| {
                        crate::numerics::pwl_repeat_geometry(first.0, last.0, repeat_from)
                            .map(|(start, period)| (start + *delay, period))
                    }),
                    tstop,
                    abort,
                    max_points,
                    exact,
                )?;
            }
            SourceSpec::PwlFile {
                path,
                time_scale,
                value_scale,
                time_offset,
                value_offset,
                delay,
                repeat_from,
                wav_channel,
                data_rule,
            } => {
                if pwl_steps_at_delay {
                    Self::add_source_clock_if_in_range(breakpoints, *delay, tstop);
                }
                if exact && pwl_waveform.file.is_none() {
                    return Err(SimulationError::Circuit(format!(
                        "physical source events require the circuit-owned PWL snapshot for '{path}'"
                    )));
                }
                let mut schedule = |wf: &crate::device::pwl_file::PwlWaveform| {
                    let repeat_from = if wf.value_scale == 0.0 {
                        None
                    } else {
                        Self::active_pwl_repeat(
                            *repeat_from,
                            wf.unscaled_points(),
                            |end| wf.time_scale < 0.0 || wf.project_time(end, *delay) <= tstop,
                            abort,
                        )?
                    };
                    let (times, repeat) = wf.event_clocks(
                        repeat_from,
                        *delay,
                        matches!(
                            context.geometry,
                            SourceBreakpointGeometry::Authored
                                | SourceBreakpointGeometry::ExactPhysicalEvents
                        ),
                    );
                    Self::add_repeating_pwl_breakpoints(
                        breakpoints,
                        times,
                        repeat,
                        tstop,
                        abort,
                        max_points,
                        exact,
                    )
                };
                match pwl_waveform.file {
                    Some(wf) => schedule(wf)?,
                    None => match crate::device::pwl_file::load_pwl_file_with_rule(
                        path,
                        *wav_channel,
                        *data_rule,
                        crate::resource::ResourceLimits::default(),
                    ) {
                        Ok(wf) => {
                            let wf = wf.with_scaling(
                                *time_scale,
                                *value_scale,
                                *time_offset,
                                *value_offset,
                            );
                            schedule(&wf)?;
                        }
                        Err(err) => {
                            log::warn!(
                                "Failed to load PWL file '{}' for breakpoint extraction: {}",
                                path,
                                err
                            );
                        }
                    },
                }
            }
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                rise,
                fall,
                sample,
                data,
                repeat_count,
            } => {
                if ![*vhi, *vlo, *delay, *rise, *fall, *sample]
                    .into_iter()
                    .all(Value::is_finite)
                    || *rise <= 0.0
                    || *fall <= 0.0
                    || *sample <= 0.0
                {
                    if exact {
                        return Err(SimulationError::Circuit(
                            "physical PAT event geometry is invalid".into(),
                        ));
                    }
                    return Ok(());
                }

                let mut source_times = Vec::new();
                crate::circuit::VoltageSources::visit_pat_points(
                    *vhi,
                    *vlo,
                    *rise,
                    *fall,
                    *sample,
                    data,
                    |source_time, _| source_times.push(source_time),
                );
                if source_times.is_empty() {
                    if exact {
                        return Err(SimulationError::Circuit(
                            "physical PAT event pattern is empty".into(),
                        ));
                    }
                    return Ok(());
                }

                let Some(pattern_duration) =
                    crate::circuit::VoltageSources::pat_pattern_duration(data, *sample)
                else {
                    return Ok(());
                };
                if !pattern_duration.is_finite() || pattern_duration <= 0.0 {
                    return Ok(());
                }

                let (origin, final_start) = crate::circuit::VoltageSources::pat_cycle_bounds(
                    *delay,
                    pattern_duration,
                    *repeat_count,
                );
                let (release, hold) = crate::circuit::VoltageSources::pat_extended_hold_clocks(
                    [*delay, *rise, *fall],
                    data,
                    pattern_duration,
                    final_start,
                );
                let mut from = breakpoints.minimum_clock();
                if let Some(clock) = release {
                    Self::add_source_clock_if_in_range(breakpoints, clock, tstop);
                    from = from.max(clock);
                }
                let mut to = tstop;
                if let Some(clock) = hold {
                    if clock >= from {
                        Self::add_source_clock_if_in_range(breakpoints, clock, tstop);
                    }
                    to = to.min(clock);
                }
                if from > to {
                    return Ok(());
                }

                // The next cycle supplies the shared seam. Adding the
                // duration to an already rounded start can create a second
                // clock one ulp away from the next cycle's actual origin.
                source_times.retain(|&time| time >= 0.0 && time < pattern_duration);
                let start_at =
                    |index| crate::numerics::scaled_table_time(index, pattern_duration, origin);
                let mut cycle =
                    (crate::numerics::source_cycle_position(from, origin, pattern_duration) - 1.0)
                        .floor()
                        .max(0.0);
                let first = start_at(cycle);
                let last = to.min(final_start);
                if first > last {
                    return Ok(());
                }
                Self::check_periodic_source_schedule(
                    crate::numerics::source_cycle_position(last, first, pattern_duration),
                    source_times.len(),
                    max_points,
                )?;

                let mut previous = None;
                for index in 0usize.. {
                    if index.is_multiple_of(1024) {
                        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
                    }
                    let start = start_at(cycle);
                    if start > last {
                        break;
                    }
                    if !start.is_finite() || previous.is_some_and(|prior| start <= prior) {
                        return Err(SimulationError::Circuit(format!(
                            "transient PAT period {pattern_duration:.17e} cannot advance a represented source-event clock near {start:.17e}"
                        )));
                    }
                    previous = Some(start);
                    for &source_time in &source_times {
                        let clock = start + source_time;
                        if clock >= from {
                            Self::add_source_clock_if_in_range(breakpoints, clock, to);
                        }
                    }
                    if start == final_start && start + pattern_duration >= from {
                        Self::add_source_clock_if_in_range(
                            breakpoints,
                            start + pattern_duration,
                            to,
                        );
                    }
                    if start == last {
                        break;
                    }
                    cycle += 1.0;
                }
            }
            SourceSpec::ExpTrain(train) => {
                let from = breakpoints.minimum_clock();
                Self::check_periodic_source_schedule(
                    train.complete_cycles_between(from, tstop),
                    2,
                    max_points,
                )?;
                for (visited, time) in train.edges_between(from, tstop).enumerate() {
                    Self::add_source_clock_if_in_range(breakpoints, time, tstop);
                    if visited % 1024 == 0 {
                        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
                    }
                }
                return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
            }
            SourceSpec::Prbs(prbs) => {
                let from = breakpoints.minimum_clock();
                for (visited, time) in prbs.edges_between(from, tstop).enumerate() {
                    Self::add_source_clock_if_in_range(breakpoints, time, tstop);
                    if visited % 1024 == 0 {
                        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
                    }
                }
                return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
            }
            SourceSpec::Exp { timing_rule, .. } => {
                // Xyce 7.10 ExpData inherits SourceData's no-op breakpoint
                // implementation.  Preserve ngspice/native edge scheduling,
                // but do not introduce timestep boundaries that Xyce itself
                // does not request when running in its timestep policy.
                if !exact && timestep == TimestepPolicy::Xyce {
                    return Ok(());
                }
                // The edges the waveform runtime resolves: a fall that never
                // comes is an infinite TD2, which schedules nothing.
                let (td1, _, td2, _) = crate::circuit::VoltageSources::resolve_exp_timing_on_basis(
                    spec, defaults, rules,
                )
                .expect("EXP source");
                Self::add_source_clock_if_in_range(breakpoints, td1, tstop);
                if timing_rule.schedules_fall(td1, td2) {
                    Self::add_source_clock_if_in_range(breakpoints, td2, tstop);
                }
                if exact {
                    return Self::check_source_breakpoint_collection(
                        breakpoints,
                        abort,
                        max_points,
                    );
                }
            }
            // ngspice's SFFM is exactly 0 until TD and generally
            // discontinuous there (vsrcload.c), so that dialect schedules the
            // switch-on instant. The other dialects do not read TD.
            SourceSpec::Sffm { delay, .. } => {
                if rules.dialect == crate::engine::SpiceDialect::Ngspice {
                    Self::add_source_clock_if_in_range(breakpoints, *delay, tstop);
                }
            }
            // AM is an ngspice/RSpice extension rather than a Xyce 7.10
            // SourceData family, so retain its established edge scheduling.
            SourceSpec::Am { delay, .. } => {
                Self::add_source_clock_if_in_range(breakpoints, *delay, tstop);
            }
        }
        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)
    }

    // A repeat starting on a hold contributes no events if every later
    // interval stays at that level. Work in raw time so a rounded offset
    // cannot hide a short ramp, and keep every knot of the first pass.
    fn active_pwl_repeat(
        repeat_from: Option<Value>,
        mut points: impl DoubleEndedIterator<Item = (Value, Value)> + Clone,
        reaches_tail: impl FnOnce(Value) -> bool,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, SimulationError> {
        let Some(start) = repeat_from else {
            return Ok(None);
        };
        let (Some((first, _)), Some((mut end, level))) =
            (points.clone().next(), points.next_back())
        else {
            return Ok(None);
        };
        // Test the authored end before discarding out-of-range clocks.
        // An overflowing last knot must not turn a finite prefix into a loop.
        if !reaches_tail(end) {
            return Ok(None);
        }
        let start = start.max(first);
        for (index, (time, value)) in points.rev().enumerate() {
            if end <= start {
                break;
            }
            if value != level {
                return Ok(repeat_from);
            }
            if index.is_multiple_of(1024) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            end = time;
        }
        Ok(None)
    }

    fn add_repeating_pwl_breakpoints<I>(
        breakpoints: &mut impl SourceClockSink,
        times: I,
        repeat: Option<(Value, Value)>,
        tstop: Value,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
        exact: bool,
    ) -> Result<(), crate::engine::SimulationError>
    where
        I: IntoIterator<Item = Value>,
    {
        // A future repeat can collapse onto one represented clock after
        // shifting by TD. Still schedule the prefix, and require a usable
        // period only if the repeat is in range (including reverse files).
        let repeat = repeat.filter(|&(start, period)| {
            !(period > 0.0 && start > tstop || period < 0.0 && start < breakpoints.minimum_clock())
        });
        // Reversed file playback replays toward earlier clocks. The
        // per-knot physical iterator already handles both directions.
        if exact || repeat.is_some_and(|(_, period)| period < 0.0) {
            return Self::add_exact_pwl_clock_stream(
                breakpoints,
                times,
                repeat,
                tstop,
                abort,
                max_points,
            );
        }
        let mut retained_times = Vec::new();
        for (index, time) in times.into_iter().enumerate() {
            if index.is_multiple_of(1024) {
                Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
            }
            if time.is_finite() {
                retained_times.push(time);
            }
        }
        let times = retained_times;
        if times.is_empty() {
            return Ok(());
        }
        for (index, &time) in times.iter().enumerate() {
            if index.is_multiple_of(1024) {
                Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
            }
            Self::add_source_clock_if_in_range(breakpoints, time, tstop);
        }

        let Some((repeat_start, period)) = repeat else {
            return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
        };
        let Some(&last) = times.last() else {
            return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
        };
        if !repeat_start.is_finite() || !period.is_finite() || period <= 0.0 {
            return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
        }
        if repeat_start >= last {
            return Err(crate::engine::SimulationError::Circuit(format!(
                "transient PWL period {period:.17e} cannot advance a represented source-event clock near {last:.17e}"
            )));
        }

        let repeating_knots = times
            .iter()
            .copied()
            .filter(|time| *time >= repeat_start)
            .collect::<Vec<_>>();
        if repeating_knots.is_empty() {
            return Self::check_source_breakpoint_collection(breakpoints, abort, max_points);
        }
        let lower = breakpoints.minimum_clock();
        Self::check_periodic_source_schedule(
            (tstop - repeat_start.max(lower)) / period,
            repeating_knots.len(),
            max_points,
        )?;
        // A negative file offset can put millions of complete cycles
        // before zero. Keep a neighbouring cycle for quotient rounding,
        // and the original cycle index for every represented knot clock.
        let mut cycle =
            (crate::numerics::source_cycle_position(lower, last, period).floor() - 1.0).max(1.0);
        let mut previous_seam = crate::numerics::scaled_table_time(cycle - 1.0, period, last);
        loop {
            if (cycle as usize).is_multiple_of(1024) {
                Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
            }
            let next_seam = crate::numerics::scaled_table_time(cycle, period, last);
            if !cycle.is_finite() || (previous_seam < tstop && next_seam <= previous_seam) {
                return Err(crate::engine::SimulationError::Circuit(format!(
                    "transient PWL period {period:.17e} cannot advance a represented source-event clock near {previous_seam:.17e}"
                )));
            }
            previous_seam = next_seam;
            let mut added = false;
            for &time in &repeating_knots {
                let repeated =
                    crate::numerics::pwl_event_clock(time, repeat_start, last, period, cycle);
                if repeated > tstop {
                    continue;
                }
                Self::add_source_clock_if_in_range(breakpoints, repeated, tstop);
                added = true;
            }
            if !added || next_seam >= tstop {
                break;
            }
            cycle += 1.0;
        }
        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)
    }

    fn add_exact_pwl_clock_stream<I: IntoIterator<Item = Value>>(
        clocks: &mut impl SourceClockSink,
        times: I,
        repeat: Option<(Value, Value)>,
        stop: Value,
        abort: &dyn AbortSignal,
        max_points: usize,
    ) -> Result<(), SimulationError> {
        let mut last = None;
        for (index, time) in times.into_iter().enumerate() {
            if index.is_multiple_of(1024) {
                Self::check_source_breakpoint_collection(clocks, abort, max_points)?;
            }
            if !time.is_finite() {
                continue;
            }
            last = Some(time); // Original raw-clock order, including reverse file scaling.
            clocks.add_in_range(time, stop);
            if let Some((start, period)) = repeat
                && period.is_finite()
                && period != 0.0
                && time != start
                && (if period > 0.0 {
                    time > start
                } else {
                    time < start
                })
            {
                Self::add_exact_source_clock_train(
                    clocks,
                    (time, period, 1.0),
                    stop,
                    abort,
                    max_points,
                )?;
            }
        }
        if let (Some(last), Some((start, period))) = (last, repeat)
            && period != 0.0
        {
            if !start.is_finite()
                || !period.is_finite()
                || (if period > 0.0 {
                    start >= last
                } else {
                    start <= last
                })
            {
                return Err(SimulationError::Circuit(format!(
                    "physical PWL period {period:.17e} cannot advance a represented source-event clock near {last:.17e}"
                )));
            }
            // A fractional repeat start need not coincide with an input knot.
            // Its reset still owns the exact last + period*k seam clock.
            Self::add_exact_source_clock_train(
                clocks,
                (last, period, 0.0),
                stop,
                abort,
                max_points,
            )?;
        }
        Self::check_source_breakpoint_collection(clocks, abort, max_points)
    }

    fn add_exact_source_clock_train(
        clocks: &mut impl SourceClockSink,
        geometry: (Value, Value, Value),
        stop: Value,
        abort: &dyn AbortSignal,
        max_points: usize,
    ) -> Result<(), SimulationError> {
        let (origin, period, first_cycle) = geometry;
        let lower = clocks.minimum_clock();
        if lower > stop {
            return Self::check_source_breakpoint_collection(clocks, abort, max_points);
        }
        let forward = period > 0.0;
        // Budget only the active part of the train. A late activation
        // can leave no repetitions at all in the requested window.
        let first = origin + period * first_cycle;
        let (edge, end) = if forward {
            (lower.max(first), stop)
        } else {
            (stop.min(first), lower)
        };
        if (forward && edge > end) || (!forward && edge < end) {
            return Self::check_source_breakpoint_collection(clocks, abort, max_points);
        }
        let distance = crate::numerics::source_cycle_position(edge, origin, period);
        if !distance.is_finite() {
            return Err(SimulationError::Circuit(
                "physical PWL initial cycle is not representable".into(),
            ));
        }
        // Skip an inactive prefix, retaining a neighbouring cycle to protect
        // the boundary against rounding of the quotient. Preserve the same
        // multiply-then-add event clock as sided waveform evaluation.
        let mut cycle = (distance.floor() - 1.0).max(first_cycle);
        Self::check_periodic_source_schedule((end - edge) / period, 1, max_points)?;
        let mut at = crate::numerics::scaled_table_time(cycle, period, origin);
        loop {
            Self::check_source_breakpoint_collection(clocks, abort, max_points)?;
            if (forward && at > stop) || (!forward && at < lower) {
                break;
            }
            if !at.is_finite() {
                return Err(SimulationError::Circuit(
                    "physical PWL event clock is not finite".into(),
                ));
            }
            clocks.add_in_range(at, stop);
            if (forward && at == stop) || (!forward && at == lower) {
                break;
            }
            let next_cycle = cycle + 1.0;
            let next = crate::numerics::scaled_table_time(next_cycle, period, origin);
            if next_cycle <= cycle || (if forward { next <= at } else { next >= at }) {
                return Err(SimulationError::Circuit(format!(
                    "physical PWL period {period:.17e} cannot advance a represented source-event clock near {at:.17e}"
                )));
            }
            cycle = next_cycle;
            at = next;
        }
        Self::check_source_breakpoint_collection(clocks, abort, max_points)
    }

    /// Refuse a repeating source schedule the breakpoint table cannot take
    /// before enumerating it.
    ///
    /// `cycles` is the schedule's own cycle count, its window over its
    /// period, and `edges` the clocks one cycle adds. A cycle adds at least
    /// one clock of its own, so more cycles than the table's policy holds
    /// are refused up front. Clocks shared with other sources are not
    /// counted, so the per-cycle check against the actual table stays
    /// authoritative for the union. The table the schedule fills is then
    /// confirmed with the allocator. Nothing else bounds the count: ngspice
    /// and Xyce schedule a repeating source for as many periods as the run
    /// spans.
    fn check_periodic_source_schedule(
        cycles: Value,
        edges: usize,
        max_points: usize,
    ) -> Result<(), SimulationError> {
        let cycles = if cycles.is_nan() {
            0
        } else {
            // A float-to-integer cast saturates: an unbounded window is
            // `usize::MAX` cycles, which every check below refuses.
            cycles.max(0.0).floor() as usize
        };
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            cycles,
            max_points,
        )?;
        crate::analysis::confirm_working_values(
            "transient source-event schedule",
            cycles.saturating_mul(edges.max(1)),
        )?;
        Ok(())
    }

    fn check_source_breakpoint_collection(
        breakpoints: &impl SourceClockSink,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
    ) -> Result<(), crate::engine::SimulationError> {
        Self::check_source_breakpoint_count(breakpoints.clock_count(), abort, max_points)
    }

    fn check_source_breakpoint_count(
        count: usize,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
    ) -> Result<(), crate::engine::SimulationError> {
        if abort.is_aborted() {
            return Err(crate::engine::SimulationError::Aborted);
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            count,
            max_points,
        )?;
        Ok(())
    }

    /// Reserve room around native sample clocks. A soft breakpoint
    /// inside the clock floor cannot displace a source. OUTPUTTIMEPOINTS
    /// needs an exact row and must report such a conflict at admission.
    fn fit_native_user_clocks(
        retained: &mut Vec<Value>,
        existing: &[Value],
        output: &[Value],
        stop: Value,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Value, crate::engine::SimulationError> {
        use crate::numerics::integration::{clock_resolution, coincides_before};
        let same_clock = |a, b| coincides_before(a, b, clock_resolution(a));
        let mut tightest = Value::INFINITY;
        let mut cursor = 0;
        let mut previous: Value = 0.;
        let mut keep = 0;
        for i in 0..retained.len() {
            if i % 256 == 0 && abort.is_aborted() {
                return Err(crate::engine::SimulationError::Aborted);
            }
            let time = retained[i];
            while cursor < existing.len() && existing[cursor] < time {
                cursor += 1;
            }
            let left = previous.max(existing[..cursor].last().copied().unwrap_or(0.));
            let right = existing.get(cursor).copied().unwrap_or(stop);
            if same_clock(left, time) || same_clock(time, right) {
                if output.binary_search_by(|v| v.total_cmp(&time)).is_ok() {
                    return Err(crate::engine::SimulationError::Circuit(format!(
                        "OUTPUTTIMEPOINTS time {time:e} is not exactly representable beside a native breakpoint"
                    )));
                }
                continue;
            }
            if left < time {
                tightest = tightest.min(time - left);
            }
            if time < right {
                tightest = tightest.min(right - time);
            }
            retained[keep] = time;
            keep += 1;
            previous = time;
        }
        retained.truncate(keep);
        Ok(tightest)
    }

    pub(super) fn add_user_transient_breakpoints(
        breakpoints: &mut BreakpointManager,
        netlist: &crate::netlist::Netlist,
        window: BreakpointWindow,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
        source_values: usize,
    ) -> Result<(), crate::engine::SimulationError> {
        let tstop = window.tstop;
        let native = window.timestep == TimestepPolicy::Native
            && window.rules.dialect == SpiceDialect::BestAvailable;
        let equality = if native {
            0.
        } else {
            crate::numerics::integration::XYCE_BREAKPOINT_TOLERANCE
        };
        if !netlist.options.output_time_points.is_empty() {
            let transient_analyses = netlist
                .analyses
                .iter()
                .filter_map(|analysis| match analysis {
                    crate::netlist::AnalysisCommand::Tran { stop, start, .. } => {
                        Some((*stop, *start))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !matches!(transient_analyses.as_slice(), [(stop, None)] if stop.to_bits() == tstop.to_bits())
            {
                return Err(crate::engine::SimulationError::Circuit(
                    "OUTPUTTIMEPOINTS currently requires one selected .TRAN analysis with omitted TSTART"
                        .to_string(),
                ));
            }
            if let Some(time) = netlist
                .options
                .output_time_points
                .iter()
                .find(|time| **time > tstop)
            {
                return Err(crate::engine::SimulationError::Circuit(format!(
                    "OUTPUTTIMEPOINTS time {time} exceeds the selected transient stop {tstop}"
                )));
            }
            if !native
                && netlist.options.output_time_points.windows(2).any(|times| {
                    times[0].to_bits() != times[1].to_bits()
                        && (times[1] - times[0]).abs() <= equality
                })
            {
                return Err(crate::engine::SimulationError::Circuit(
                    "OUTPUTTIMEPOINTS contains distinct times inside the Xyce breakpoint equality tolerance"
                        .to_string(),
                ));
            }
            let conflicts_with = |time: Value, sorted: &[Value]| {
                let position = sorted.partition_point(|candidate| *candidate < time);
                sorted
                    .get(position.saturating_sub(1)..position.saturating_add(1).min(sorted.len()))
                    .into_iter()
                    .flatten()
                    .any(|candidate| {
                        candidate.to_bits() != time.to_bits()
                            && (*candidate - time).abs() <= equality
                    })
            };
            if !native
                && netlist.options.output_time_points.iter().any(|time| {
                    conflicts_with(*time, breakpoints.times())
                        || conflicts_with(*time, &netlist.options.timeint_breakpoints)
                })
            {
                return Err(crate::engine::SimulationError::Circuit(
                    "OUTPUTTIMEPOINTS is not exactly representable beside an existing Xyce breakpoint"
                        .to_string(),
                ));
            }
        }
        let accurate_fft_points = if super::fft::uses_accurate_sampling(netlist) {
            netlist
                .fft_analyses
                .iter()
                .map(|analysis| {
                    analysis
                        .points
                        .saturating_sub(usize::from(analysis.start.unwrap_or(0.0) == 0.0))
                })
                .fold(0usize, usize::saturating_add)
        } else {
            0
        };
        let requested = netlist
            .options
            .output_time_points
            .len()
            .saturating_add(netlist.options.timeint_breakpoints.len())
            .saturating_add(accurate_fft_points);
        if requested == 0 {
            return Self::check_source_breakpoint_count(
                breakpoints.times().len().saturating_add(source_values),
                abort,
                max_points,
            );
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            requested.saturating_add(source_values),
            max_points,
        )?;
        let mut retained = Vec::new();
        retained.try_reserve_exact(requested).map_err(|_| {
            crate::engine::SimulationError::Circuit(
                "transient user-breakpoint schedule allocation failed".to_string(),
            )
        })?;
        for (index, time) in netlist
            .options
            .output_time_points
            .iter()
            .chain(&netlist.options.timeint_breakpoints)
            .copied()
            .enumerate()
        {
            if index % 256 == 0 && abort.is_aborted() {
                return Err(crate::engine::SimulationError::Aborted);
            }
            if !time.is_finite() || time < 0.0 {
                return Err(crate::engine::SimulationError::Circuit(format!(
                    "transient user-breakpoint schedule contains invalid time {time}"
                )));
            }
            if time <= tstop {
                retained.push(if time == 0.0 { 0.0 } else { time });
            }
        }
        if super::fft::uses_accurate_sampling(netlist) {
            let mut authored_sample = 0usize;
            for analysis in &netlist.fft_analyses {
                for sample in 0..analysis.points {
                    if authored_sample.is_multiple_of(256) && abort.is_aborted() {
                        return Err(crate::engine::SimulationError::Aborted);
                    }
                    authored_sample = authored_sample.saturating_add(1);
                    let time = super::fft::sample_time(analysis, tstop, sample);
                    if time > 0.0 && time <= tstop {
                        retained.push(time);
                    }
                }
            }
        }
        retained.sort_by(Value::total_cmp);
        retained.dedup_by(|left, right| (*left - *right).abs() <= equality);
        let existing = breakpoints.times();
        let tightest = if native {
            Self::fit_native_user_clocks(
                &mut retained,
                existing,
                &netlist.options.output_time_points,
                tstop,
                abort,
            )?
        } else {
            Value::INFINITY
        };
        let upper_bound = existing
            .len()
            .saturating_add(retained.len())
            .saturating_add(source_values);
        if upper_bound > max_points {
            let mut existing_index = 0usize;
            let mut retained_index = 0usize;
            let mut union_count = 0usize;
            let mut last: Option<Value> = None;
            while existing_index < existing.len() || retained_index < retained.len() {
                let value = match (
                    existing.get(existing_index).copied(),
                    retained.get(retained_index).copied(),
                ) {
                    (Some(established), Some(candidate))
                        if (established - candidate).abs() <= equality =>
                    {
                        existing_index += 1;
                        retained_index += 1;
                        established
                    }
                    (Some(established), Some(candidate))
                        if established.total_cmp(&candidate).is_le() =>
                    {
                        existing_index += 1;
                        established
                    }
                    (Some(_), Some(candidate)) => {
                        retained_index += 1;
                        candidate
                    }
                    (Some(established), None) => {
                        existing_index += 1;
                        established
                    }
                    (None, Some(candidate)) => {
                        retained_index += 1;
                        candidate
                    }
                    (None, None) => break,
                };
                if last.is_none_or(|last| (value - last).abs() > equality) {
                    union_count = union_count.saturating_add(1);
                    last = Some(value);
                }
            }
            crate::resource::ResourceLimitError::ensure(
                crate::resource::ResourceKind::ResultValues,
                union_count.saturating_add(source_values),
                max_points,
            )?;
        }
        if tightest.is_finite() {
            breakpoints.preserve_native_gap(tightest);
        }
        breakpoints.extend(retained);
        Self::check_source_breakpoint_count(
            breakpoints.clock_count().saturating_add(source_values),
            abort,
            max_points,
        )
    }

    /// Locate comparisons separately, including nested predicates false at
    /// both ends of a trial step. Only voltages fixed by ideal branch
    /// equations can be predicted without solving the circuit.
    fn collect_pwl_comparison_clocks(
        circuit: &crate::circuit::CircuitData,
        window: BreakpointWindow,
        clocks: &mut BreakpointManager,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
    ) -> Result<(), crate::engine::SimulationError> {
        let drives = std::cell::OnceCell::new();
        // Identical weighted source sums share one knot traversal. Keep the
        // weights as bits for grouping, in expression order for evaluation.
        let mut thresholds = std::collections::BTreeMap::<_, Vec<_>>::new();
        let mut cancelled = false;
        circuit
            .behavioral_sources
            .visit_affine_voltage_groups(|terms, levels| {
                if !cancelled
                    && let Some(known) = drives.get_or_init(|| VoltageDrives::new(circuit, abort))
                    && let Some(key) = known.expression(terms)
                {
                    let collected = thresholds.entry(key).or_default();
                    for level in levels {
                        if collected.len().is_multiple_of(256) && abort.is_aborted() {
                            cancelled = true;
                            return;
                        }
                        collected.push(level);
                    }
                }
            });
        if cancelled || matches!(drives.into_inner(), Some(None)) {
            return Err(SimulationError::Aborted);
        }
        // PULSE ramps are affine between their physical edges, including
        // the end of a bounded train. Use the same defaults as evaluation
        // even when a checkpoint shortens this scheduling window.
        let context = SourceBreakpointContext {
            basis: circuit
                .independent_source_time_basis()
                .map_err(SimulationError::Circuit)?,
            geometry: SourceBreakpointGeometry::ExactPhysicalEvents,
        };
        let sources = &circuit.voltage_sources;
        for (terms, mut levels) in thresholds {
            Self::check_source_breakpoint_collection(clocks, abort, max_points)?;
            let mut knots = clocks.empty_like();
            let mut inline = None;
            let mut external = None;
            let mut activation = None;
            for &(index, _) in &terms {
                if let Some(spec) = &sources.source_specs[index] {
                    let spec = VoltageDrives::waveform(spec);
                    let snapshot = sources.pwl_snapshot(index);
                    // Stream a single nonrepeating waveform directly. Even
                    // a large PWL needs no second copy of its knot schedule.
                    if terms.len() == 1 {
                        use crate::netlist::SourceSpec;
                        match (spec, snapshot.file) {
                            (
                                SourceSpec::Pwl {
                                    points,
                                    delay,
                                    repeat_from: None,
                                },
                                _,
                            ) if snapshot.sorted => {
                                inline = Some(points.iter().map(move |&(t, _)| t + delay));
                                activation = Some(*delay);
                            }
                            (
                                SourceSpec::PwlFile {
                                    delay,
                                    repeat_from: None,
                                    ..
                                },
                                Some(file),
                            ) if file.time_scale > 0.0 => {
                                external = Some(file.scaled_knot_times().map(move |t| t + delay));
                                activation = Some(*delay);
                            }
                            _ => {}
                        }
                        if activation.is_some() {
                            break;
                        }
                    }
                    Self::add_source_spec_breakpoints_with_pwl(
                        &mut knots, spec, snapshot, window, context, abort, max_points,
                    )?;
                }
            }
            // On a rising ramp >= changes before > at the same level.
            // Visit crossings in time order so a merged pair retains the
            // incoming value, even for u(x) and sgn(x) with a distinct zero.
            levels.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
            levels.dedup();
            let voltage = |time, side| {
                terms
                    .iter()
                    .map(|&(index, bits)| {
                        Value::from_bits(bits)
                            * sources.transient_value_at_on_side(index, time, side)
                    })
                    .sum::<Value>()
            };
            // Bisect the interpolation used when the solver lands on the
            // comparison clock. Even within a continuous ramp, the published
            // and physical calculations can round to opposite sides of a
            // strict threshold. Merging adjacent clocks retains the first.
            let landing_side = if window.rules.dialect == SpiceDialect::BestAvailable {
                SourceTimeSide::LeftLimit
            } else {
                SourceTimeSide::Published
            };
            // The sorted union partitions the weighted sum into affine
            // segments. At a repeated seam or duplicate knot, the value
            // at the clock itself need not agree with either adjacent side.
            let mut start = 0.0;
            // An offset can shift a file knot before TD. Only a dialect
            // that holds zero until TD can skip such knots.
            let direct = activation
                .filter(|_| {
                    crate::circuit::VoltageSources::pwl_is_zero_before_delay(window.rules.dialect)
                })
                .into_iter()
                .chain(inline.into_iter().flatten())
                .chain(external.into_iter().flatten());
            let stops = direct
                .take_while(|t| *t <= window.tstop)
                .chain(knots.times().iter().copied())
                .chain([window.tstop]);
            for (segment, stop) in stops.enumerate() {
                if segment.is_multiple_of(256) {
                    Self::check_source_breakpoint_collection(clocks, abort, max_points)?;
                }
                if !stop.is_finite() || start >= stop {
                    continue;
                }
                let from = voltage(start, SourceTimeSide::RightLimit);
                let to = voltage(stop, SourceTimeSide::LeftLimit);
                for (t0, t1, lo, hi) in [
                    (
                        start,
                        start,
                        voltage(start, SourceTimeSide::Published),
                        from,
                    ),
                    (start, stop, from, to),
                    (stop, stop, to, voltage(stop, SourceTimeSide::Published)),
                ] {
                    if !lo.is_finite() || !hi.is_finite() || lo == hi {
                        continue;
                    }
                    let first = levels.partition_point(|&(v, _)| v < lo.min(hi));
                    let rest = &levels[first..];
                    let count = rest.partition_point(|&(v, _)| v <= lo.max(hi));
                    for i in 0..count {
                        let (level, inclusive) = rest[if lo < hi { i } else { count - i - 1 }];
                        let high = |v| v > level || (inclusive && v == level);
                        if high(lo) == high(hi) {
                            continue;
                        }
                        Self::check_source_breakpoint_collection(clocks, abort, max_points)?;
                        if t0 == t1 || level == lo || level == hi {
                            clocks.add(if level == lo { t0 } else { t1 });
                            continue;
                        }
                        // Bisect the actual source interpolation and rounding,
                        // retaining both sides as for a TIME comparison.
                        let mut left = t0.to_bits();
                        let mut right = t1.to_bits();
                        // A linear estimate usually leaves just one or two
                        // representable times to test. Always check both
                        // sides against the source, falling back to the
                        // original bracket if the estimate overflows.
                        let guess = t0 + (t1 - t0) * ((level - lo) / (hi - lo));
                        for probe in [guess.next_down(), guess.next_up()] {
                            if probe > Value::from_bits(left) && probe < Value::from_bits(right) {
                                if high(voltage(probe, landing_side)) == high(lo) {
                                    left = probe.to_bits();
                                } else {
                                    right = probe.to_bits();
                                }
                            }
                        }
                        while right - left > 1 {
                            let mid = left + (right - left) / 2;
                            if high(voltage(Value::from_bits(mid), landing_side)) == high(lo) {
                                left = mid;
                            } else {
                                right = mid;
                            }
                        }
                        clocks.add(Value::from_bits(left));
                        clocks.add(Value::from_bits(right));
                    }
                }
                start = stop;
            }
        }
        Self::check_source_breakpoint_collection(clocks, abort, max_points)
    }

    pub(in crate::engine) fn collect_transient_source_breakpoints(
        circuit: &crate::circuit::CircuitData,
        window: BreakpointWindow,
        breakpoints: &mut BreakpointManager,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
        checkpoint_stop: Option<&mut Value>,
    ) -> Result<IncomingSources, crate::engine::SimulationError> {
        let BreakpointWindow {
            tstop, timestep, ..
        } = window;
        let initial_tolerance = breakpoints.merge_tolerance();
        let mut schedule = SourceSchedule {
            manager: breakpoints,
            native_stop: (timestep == TimestepPolicy::Native).then_some(tstop),
            adjacent: false,
        };
        Self::collect_independent_source_breakpoints(
            circuit,
            window,
            None,
            &mut schedule,
            abort,
            max_points,
            SourceBreakpointGeometry::Authored,
        )?;
        let mut incoming = IncomingSources::default();
        if schedule.adjacent
            && let Some(range) = breakpoints.coalesce_native_source_clocks(tstop, initial_tolerance)
        {
            let mut merged = CoalescedSources {
                targets: breakpoints.times(),
                range,
                cursor: 0,
                owner: None,
                incoming: IncomingSources::default(),
            };
            Self::collect_independent_source_breakpoints(
                circuit,
                window,
                None,
                &mut merged,
                abort,
                max_points,
                SourceBreakpointGeometry::Authored,
            )?;
            incoming = merged.incoming;
        }

        // A decimal stop and a corner computed by adding intervals can
        // round to adjacent clocks (e.g. 3 ns and 2 ns + 1 ns). Preserve
        // the source clock at this seam. Resolve it before collecting
        // device, expression and user events, which cannot extend the stop.
        if let Some(stop) = checkpoint_stop {
            let source = breakpoints.snap_to_breakpoint(*stop);
            if source == stop.next_up() && source < tstop {
                *stop = source;
            }
        }

        // The native policy solves a landing on a corner of a behavioral
        // expression's own clock at order one
        // (`BreakpointLanding::ExpressionClock`), so those times are gathered
        // apart and recorded as such; the reference policies merge them.
        let mut expression_clocks =
            (timestep == TimestepPolicy::Native).then(|| breakpoints.empty_like());
        let clocks = expression_clocks.as_mut().unwrap_or(&mut *breakpoints);
        Self::collect_pwl_comparison_clocks(circuit, window, clocks, abort, max_points)?;
        for switch in &circuit.generic_switches {
            for &time in switch.time_breakpoints() {
                Self::add_breakpoint_if_in_range(clocks, time, tstop);
            }
        }

        circuit
            .behavioral_sources
            .collect_transient_breakpoints(tstop, clocks, abort, max_points, false)?;
        circuit
            .capacitors
            .collect_transient_breakpoints(tstop, clocks, abort, max_points, false)?;
        if let Some(mut expression_clocks) = expression_clocks {
            breakpoints.extend_expression_clocks(&mut expression_clocks);
        } else if timestep == TimestepPolicy::Xyce {
            breakpoints.restart_at_samples();
        }

        for instance in &circuit.xspice_instances {
            match instance.transient_breakpoints() {
                Ok(times) => {
                    for time in times {
                        Self::add_breakpoint_if_in_range(breakpoints, time, tstop);
                    }
                }
                Err(err) => {
                    log::warn!(
                        "Could not collect the transient breakpoints of code model '{}': {}",
                        instance.model_name(),
                        err
                    );
                }
            }
        }

        Self::check_source_breakpoint_count(
            breakpoints
                .clock_count()
                .saturating_add(incoming.stored_values()),
            abort,
            max_points,
        )?;
        Ok(incoming)
    }

    /// Collect authored independent-source events, optionally restricted to a
    /// case-folded source-name set. This is deliberately narrower than the
    /// transient integrator's complete breakpoint schedule: envelope
    /// event-aligned sampling must follow the selected modulation sources,
    /// not internal switch, transmission-line, or code-model events.
    pub(in crate::engine) fn collect_independent_source_breakpoints(
        circuit: &crate::circuit::CircuitData,
        window: BreakpointWindow,
        selected_sources: Option<&std::collections::HashSet<String>>,
        breakpoints: &mut impl SourceClockSink,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
        geometry: SourceBreakpointGeometry,
    ) -> Result<(), crate::engine::SimulationError> {
        let source_basis = circuit
            .independent_source_time_basis()
            .map_err(crate::engine::SimulationError::Circuit)?;
        for (index, (owner, name, spec, pwl_waveform)) in
            source_events::owned_sources(circuit).enumerate()
        {
            if index % 256 == 0 {
                Self::check_source_breakpoint_collection(breakpoints, abort, max_points)?;
            }
            if selected_sources
                .is_some_and(|selected| !selected.contains(name.to_ascii_lowercase().as_str()))
            {
                continue;
            }
            breakpoints.begin_source(owner);
            Self::add_source_spec_breakpoints_with_pwl(
                breakpoints,
                spec,
                pwl_waveform,
                window,
                SourceBreakpointContext {
                    basis: source_basis,
                    geometry,
                },
                abort,
                max_points,
            )?;
        }
        Self::check_source_breakpoint_collection(breakpoints, abort, max_points)
    }

    #[inline]
    pub(super) fn schedule_dynamic_tline_breakpoint(
        breakpoints: &mut BreakpointManager,
        arrival: Value,
        tstop: Value,
        sink: DynamicBreakpointSink<'_>,
    ) {
        let DynamicBreakpointSink {
            pending_dynamic_breakpoints,
        } = sink;
        if !(arrival.is_finite() && arrival >= 0.0 && arrival <= tstop) {
            return;
        }

        if breakpoints.add(arrival) {
            pending_dynamic_breakpoints.push(arrival);
        }
    }
}

#[cfg(test)]
mod source_side_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn roundoff_event_remainders_use_two_supported_intervals() {
        for (time, target, maximum) in [
            (2.959999999999997e-9, 3.0000000000000004e-9, 4e-11),
            (1.995999999999997e-9, 2e-9, 4e-12),
        ] {
            let minimum = maximum * 1e-11;
            for is_stop_time in [false, true] {
                let dt = fit_model_interval(
                    time,
                    target,
                    maximum,
                    minimum,
                    maximum,
                    maximum,
                    is_stop_time,
                )
                .unwrap();
                assert_eq!(dt, (target - time) * 0.5);
                assert!(dt >= minimum && dt <= maximum);
                let next = time + dt;
                let last = fit_model_interval(
                    next,
                    target,
                    maximum,
                    minimum,
                    maximum,
                    maximum,
                    is_stop_time,
                )
                .unwrap();
                assert_eq!(last, target - next);
                assert!(last >= minimum && last <= maximum);
                assert_eq!(next + last, target);
            }
        }
        // An ordinary short final interval is not roundoff. Nor should a
        // tighter adaptive/model proposal be enlarged to reach the event.
        assert_eq!(
            fit_model_interval(0.0, 1.01, 1.0, 1e-8, 2.0, 1.0, false).unwrap(),
            1.0,
        );
        assert_eq!(
            fit_model_interval(0.0, 1.01, 0.1, 1e-8, 2.0, 0.2, false).unwrap(),
            0.1,
        );
    }

    #[test]
    fn a_capped_step_can_reach_the_clock_even_if_subtraction_rounds_up() {
        let time = 0.01;
        let target: f64 = 0.010000000000013;
        let cap = 13e-15;
        assert_eq!(time + cap, target);
        assert!(target - time > cap);
        for stop in [false, true] {
            let fit = |end| fit_model_interval(time, end, 10e-15, 10e-15, 1e-3, cap, stop);
            let shorter = fit(target.next_down()).unwrap();
            assert!(shorter <= cap);
            assert_eq!(time + shorter, target.next_down());
            assert_eq!(fit(target).unwrap(), cap);
            assert!(fit(target.next_up()).is_err());
        }
    }

    #[test]
    fn model_interval_preserves_both_bounds_and_a_representable_event_gap() {
        // The quotient rounds to 249 although 249 maximum steps fall short.
        assert_eq!(
            fit_model_interval(2e-11_f64.next_up(), 5e-9, 2e-11, 1e-20, 2e-11, 2e-11, false)
                .unwrap(),
            2e-11,
        );
        let time = 2.0100599999983166e-8;
        let target = 2.01006e-8;
        let dt = fit_model_interval(
            time,
            target,
            8.41738991333961e-21,
            1e-20,
            2e-11,
            2e-11,
            false,
        )
        .unwrap();
        assert_eq!(dt, target - time);
        assert_eq!(
            fit_model_interval(0.0, 2.5, 1.125, 1.0, 1.25, 1.25, false).unwrap(),
            1.25
        );
        assert_eq!(
            fit_model_interval(1.25, 2.5, 1.0, 1.0, 1.25, 1.25, false).unwrap(),
            1.25
        );
        assert!(fit_model_interval(0.0, 2.5, 1.125, 1.0, 1.25, 1.125, false).is_err());
        // A transient model bound need not be assumed to remain fixed forever.
        assert_eq!(
            fit_model_interval(0.0, 2.5, 1.125, 1.0, 3.0, 1.125, false).unwrap(),
            1.125
        );
        // A mandatory device/event time inside the integration floor is landed
        // at the floor, not refused: the solver has no interval to it, and its
        // own scheduler keeps the exact time.
        assert_eq!(
            fit_model_interval(0.0, 0.75, 1.0, 1.0, 3.0, 3.0, false).unwrap(),
            1.0
        );
        // A stop time the floor overshoots by more than roundoff still refuses.
        assert!(fit_model_interval(0.0, 0.75, 1.0, 1.0, 3.0, 3.0, true).is_err());
        assert_eq!(
            fit_model_interval(0.0, 100.0, 3.0, 1e-20, 5.0, 5.0, false).unwrap(),
            3.0
        );
    }

    /// A floor landing one ulp past a bound that is the floor itself.
    ///
    /// Two neighbouring points of the landing grid round independently, so the
    /// interval between them can measure a hair over `minimum`. While the
    /// model's own bound is pinned at the floor that interval has no step at
    /// all: one falls short of the target, two overshoot it by a whole floor.
    #[test]
    fn a_floor_interval_the_bound_rounds_short_of_is_one_step_not_a_refusal() {
        const FLOOR: f64 = 1.0e-14;
        let time = 2.0 * FLOOR;
        let over = (time + FLOOR).next_up().next_up();
        assert!(over - time > FLOOR, "the fixture must overshoot the floor");
        assert_eq!(
            fit_model_interval(time, over, FLOOR, FLOOR, 1.0e-3, FLOOR, false).unwrap(),
            over - time,
            "an interval that is the floor plus its own rounding is one step"
        );
        // The short side is the established rule, and is unchanged.
        assert_eq!(
            fit_model_interval(
                time,
                (time + FLOOR).next_down(),
                FLOOR,
                FLOOR,
                1.0e-3,
                FLOOR,
                false
            )
            .unwrap(),
            FLOOR
        );
        // Nothing wider: an interval the bound genuinely cannot take refuses.
        assert!(
            fit_model_interval(time, time + 1.5 * FLOOR, FLOOR, FLOOR, 1.0e-3, FLOOR, false)
                .is_err()
        );
        // The stop time keeps its own established rule for the same shape,
        // which fits the floor rather than the measured interval.
        assert_eq!(
            fit_model_interval(time, over, FLOOR, FLOOR, 1.0e-3, FLOOR, true).unwrap(),
            FLOOR
        );
    }

    use super::*;

    #[test]
    fn source_breakpoints_keep_the_waveform_defaults_when_the_window_changes() {
        let netlist = Netlist::parse(
            "source event defaults\nV1 out 0 PULSE(0 1 0.1 0 0 0.2)\nR1 out 0 1k\n.end\n",
        )
        .unwrap();
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
            let engine = Engine::new(crate::engine::SimulationConfig {
                spice_dialect: dialect,
                ..Default::default()
            });
            let mut circuit = engine.build_circuit(&netlist).unwrap();
            circuit.set_independent_source_context(
                crate::circuit::SourceTimeBasis::new(0.01, 1.0),
                dialect,
                Default::default(),
            );
            let mut events = BreakpointManager::new_with_tolerance(1e-12);
            Engine::collect_independent_source_breakpoints(
                &circuit,
                BreakpointWindow {
                    tstop: 2.5,
                    tstep_hint: 0.25,
                    timestep: crate::config::NumericalPolicy::legacy(dialect).timestep,
                    rules: dialect.into(),
                },
                None,
                &mut events,
                &crate::abort_signal::NoAbort,
                1000,
                SourceBreakpointGeometry::Authored,
            )
            .unwrap();
            // The omitted PER is the source basis's TSTOP (1 s), not the
            // window's 2.5 s, in both dialects (ngspice manual section 4.1.1,
            // Xyce 7.10). ngspice reads the zero edges as TSTEP.
            let expected = if dialect == SpiceDialect::Xyce {
                &[0.1, 0.3, 1.1, 1.3, 2.1, 2.3][..]
            } else {
                &[
                    0.1, 0.11, 0.31, 0.32, 1.1, 1.11, 1.31, 1.32, 2.1, 2.11, 2.31, 2.32,
                ][..]
            };
            for &time in expected {
                assert!(
                    events
                        .times()
                        .iter()
                        .any(|&actual| (actual - time).abs() < 1e-12),
                    "{dialect:?}: missing {time}, got {:?}",
                    events.times()
                );
            }
            assert!(
                !events
                    .times()
                    .iter()
                    .any(|&time| (time - 0.35).abs() < 1e-12)
            );
        }
    }

    fn assert_delays_close(actual: &[Value], expected: &[Value]) {
        assert_eq!(
            actual.len(),
            expected.len(),
            "actual={actual:?} expected={expected:?}"
        );
        for (&actual, &expected) in actual.iter().zip(expected) {
            let tolerance = expected.abs().max(1.0) * 1.0e-12;
            assert!(
                (actual - expected).abs() <= tolerance,
                "actual={actual:.17e} expected={expected:.17e} tolerance={tolerance:.17e}"
            );
        }
    }

    /// `PULSE(V1 V2 TD TR TF PW PER NP)` in card order, with an authored PW.
    fn pulse(card: [Value; 8]) -> crate::netlist::SourceSpec {
        let [v1, v2, delay, rise, fall, width, period, pulse_count] = card;
        crate::netlist::SourceSpec::Pulse {
            v1,
            v2,
            delay,
            rise,
            fall,
            width,
            period,
            pulse_count,
            width_defaults_to_zero: false,
            timing_rule: Default::default(),
        }
    }

    /// The breakpoints `spec` schedules over the window, merged within `tolerance`.
    fn source_breakpoints(
        tolerance: Value,
        spec: &crate::netlist::SourceSpec,
        tstop: Value,
        tstep_hint: Value,
        rules: impl Into<crate::netlist::SourceRules>,
    ) -> Vec<Value> {
        let mut breakpoints = BreakpointManager::new_with_tolerance(tolerance);
        let rules = rules.into();
        let window = BreakpointWindow {
            tstop,
            tstep_hint,
            timestep: crate::config::NumericalPolicy::legacy(rules.dialect).timestep,
            rules,
        };
        Engine::add_source_spec_breakpoints(&mut breakpoints, spec, window);
        breakpoints.times().to_vec()
    }

    #[test]
    fn numerical_policy_schedules_only_the_edges_defined_by_the_source() {
        let schedule = |spec, timestep| {
            let mut points = BreakpointManager::new();
            Engine::add_source_spec_breakpoints(
                &mut points,
                &spec,
                BreakpointWindow {
                    tstop: 10.0,
                    tstep_hint: 0.25,
                    rules: SpiceDialect::Xyce.into(),
                    timestep,
                },
            );
            points.times().to_vec()
        };
        // Negative-period Xyce pulses have no physical edges.
        for policy in [
            TimestepPolicy::Native,
            TimestepPolicy::Ngspice,
            TimestepPolicy::Xyce,
        ] {
            assert!(schedule(pulse([0., 1., 2., 1., 1., 1., -6., 0.]), policy).is_empty());
        }
        // The exponential has two edges regardless of scheduling. Only
        // Xyce's timestep controller omits them as mandatory landing times.
        let spec = crate::netlist::SourceSpec::Exp {
            v1: 0.,
            v2: 1.,
            td1: 2.,
            tau1: 1.,
            td2: 5.,
            tau2: 1.,
            timing_rule: Default::default(),
        };
        assert_eq!(schedule(spec.clone(), TimestepPolicy::Native), [2., 5.]);
        assert!(schedule(spec, TimestepPolicy::Xyce).is_empty());
    }

    #[test]
    fn pwl_comparison_ignores_overflow_beyond_the_last_active_cycle() {
        let netlist = crate::netlist::Netlist::parse(
            "late comparison\nV1 x 0 PWL(0 0 1e308 1) R=0\nRx x 0 1k\n\
             B1 y 0 V=if(V(x)>0.5,1,0)\nRy y 0 1k\n.end",
        )
        .unwrap();
        let trace = Engine::default()
            .run_tran(&netlist, 1.5e308, 1.25e307)
            .unwrap();
        assert!(trace.time.contains(&5e307));
        assert!(trace.time.contains(&1e308));
    }

    #[test]
    fn pwl_comparison_clocks_require_known_waveforms_and_respect_limits() {
        let collect = |drive: &str, input: &str, abort: &dyn AbortSignal, limit| {
            let netlist = crate::netlist::Netlist::parse(&format!(
                "* comparison clocks\n{drive}\nB1 out 0 V=IF(({input})>0.5,1,0)\nR1 out 0 1k\n.end"
            ))
            .unwrap();
            let circuit = Engine::default().build_circuit(&netlist).unwrap();
            let mut clocks = BreakpointManager::new();
            Engine::collect_pwl_comparison_clocks(
                &circuit,
                BreakpointWindow {
                    tstop: 2e-3,
                    tstep_hint: 10e-6,
                    timestep: TimestepPolicy::Native,
                    rules: SpiceDialect::BestAvailable.into(),
                },
                &mut clocks,
                abort,
                limit,
            )?;
            Ok::<_, SimulationError>(clocks.times().to_vec())
        };
        let drive = "V1 p 0 PWL(0 0 1m 1) R=0";
        assert!(matches!(
            collect(
                drive,
                "V(p)",
                &crate::abort_signal::ImmediateAbort,
                usize::MAX
            ),
            Err(SimulationError::Aborted)
        ));
        assert!(matches!(
            collect(drive, "V(p)", &NoAbort, 2),
            Err(SimulationError::ResourceLimit(_))
        ));
        // A repeated factor is a square. The ramp crosses sqrt(0.5) on
        // either side of the discontinuous reset at one millisecond.
        let crossing = 0.5_f64.sqrt() * 1e-3;
        assert_delays_close(
            &collect(drive, "V(p)*V(p)", &NoAbort, usize::MAX).unwrap(),
            &[crossing, 1e-3, 1e-3 + crossing],
        );
        for (drive, input) in [
            (drive, "V(p)*(V(p)+1)"),
            ("V1 p 0 PWL(0 0 1m 1) Rser=10\nR2 p 0 10", "V(p)"),
            (
                "V1 x 0 PWL(0 0 1m 1)\nR2 x q 1k\nC2 q 0 1n\nE1 p 0 q 0 2",
                "V(p)",
            ),
            ("V1 x 0 PWL(0 0 1m 1)\nE1 p 0 q 0 2\nE2 q 0 p 0 2", "V(p)"),
        ] {
            assert!(
                collect(drive, input, &NoAbort, usize::MAX)
                    .unwrap()
                    .is_empty(),
                "{input}, {drive}"
            );
        }
    }

    #[test]
    fn authored_schedule_union_honors_the_engine_resource_limit_before_allocation() {
        let netlist = crate::netlist::Netlist::parse(
            "bounded schedule\n\
             .TRAN 1 3\n\
             .OPTIONS OUTPUT OUTPUTTIMEPOINTS=1,2\n\
             .END\n",
        )
        .expect("bounded schedule parses");
        for source_values in [0, 3] {
            let mut breakpoints = BreakpointManager::new();
            breakpoints.add(0.0);
            breakpoints.add(3.0);

            let add = |schedule: &mut BreakpointManager, limit| {
                Engine::add_user_transient_breakpoints(
                    schedule,
                    &netlist,
                    BreakpointWindow {
                        tstop: 3.0,
                        tstep_hint: 1.0,
                        timestep: TimestepPolicy::Native,
                        rules: SpiceDialect::BestAvailable.into(),
                    },
                    &crate::abort_signal::NoAbort,
                    limit,
                    source_values,
                )
            };
            let error = add(&mut breakpoints, 3 + source_values)
                .expect_err("authored and source clocks share one engine limit");
            assert!(matches!(
                error,
                crate::engine::SimulationError::ResourceLimit(crate::resource::ResourceLimitError {
                    resource: crate::resource::ResourceKind::ResultValues,
                    requested,
                    limit,
                }) if requested == 4 + source_values && limit == 3 + source_values
            ));
            assert_eq!(
                breakpoints.times(),
                &[0.0, 3.0],
                "failed admission must not mutate the established schedule"
            );
            add(&mut breakpoints, 4 + source_values).unwrap();
            assert_eq!(breakpoints.times(), &[0., 1., 2., 3.]);
        }
    }

    #[test]
    fn smooth_delayed_source_breakpoints_follow_dialect_policy() {
        let specs = [
            crate::netlist::SourceSpec::Sin {
                offset: 0.0,
                amplitude: 1.0,
                frequency: 1.0e6,
                delay: 10.0e-9,
                damping: 0.0,
                phase: 0.0,
                cycles: None,
                timing_rule: crate::netlist::SinTimingRule::Dialect,
            },
            crate::netlist::SourceSpec::Sffm {
                offset: 0.0,
                amplitude: 1.0,
                carrier_freq: 1.0e6,
                modulation_index: 0.5,
                signal_freq: 100.0e3,
                delay: 10.0e-9,
                phase_modulation: 0.0,
                phase_carrier: 0.0,
            },
        ];

        for spec in &specs {
            for dialect in [
                crate::engine::SpiceDialect::BestAvailable,
                crate::engine::SpiceDialect::Ngspice,
            ] {
                let mut breakpoints = BreakpointManager::new();
                Engine::add_source_spec_breakpoints(
                    &mut breakpoints,
                    spec,
                    BreakpointWindow {
                        tstop: 100.0e-9,
                        tstep_hint: 1.0e-9,
                        timestep: crate::config::NumericalPolicy::legacy(dialect).timestep,
                        rules: dialect.into(),
                    },
                );
                // Only the ngspice dialect's SFFM reads TD.
                if dialect == crate::engine::SpiceDialect::BestAvailable
                    && matches!(spec, crate::netlist::SourceSpec::Sffm { .. })
                {
                    assert!(breakpoints.times().is_empty());
                } else {
                    assert_delays_close(breakpoints.times(), &[10.0e-9]);
                }
            }

            let mut xyce_breakpoints = BreakpointManager::new();
            Engine::add_source_spec_breakpoints(
                &mut xyce_breakpoints,
                spec,
                BreakpointWindow {
                    tstop: 100.0e-9,
                    tstep_hint: 1.0e-9,
                    timestep: TimestepPolicy::Xyce,
                    rules: crate::engine::SpiceDialect::Xyce.into(),
                },
            );
            assert!(xyce_breakpoints.times().is_empty());
        }
    }

    #[test]
    fn external_pwl_breakpoints_use_the_circuit_owned_snapshot() {
        let spec = crate::netlist::SourceSpec::PwlFile {
            path: "this-file-must-not-be-opened-for-breakpoints.pwl".to_string(),
            time_scale: 2.0,
            value_scale: 1.0,
            time_offset: 1.0,
            value_offset: 0.0,
            delay: 3.0,
            repeat_from: None,
            wav_channel: None,
            data_rule: Default::default(),
        };
        let waveform = crate::device::pwl_file::PwlWaveform::new(vec![(0.0, 0.0), (2.0, 1.0)])
            .expect("valid waveform")
            .with_scaling(2.0, 1.0, 1.0, 0.0);
        // Xyce 7.10 schedules TD even with a zero first level. The time
        // offset shifts both knots, but never the activation clock.
        for (dialect, expected) in [
            (crate::engine::SpiceDialect::BestAvailable, &[4.0, 8.0][..]),
            (crate::engine::SpiceDialect::Xyce, &[3.0, 4.0, 8.0][..]),
        ] {
            let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-12);

            Engine::add_source_spec_breakpoints_with_pwl(
                &mut breakpoints,
                &spec,
                crate::circuit::PwlSnapshot {
                    file: Some(&waveform),
                    sorted: false,
                },
                BreakpointWindow {
                    tstop: 10.0,
                    tstep_hint: 0.1,
                    timestep: TimestepPolicy::Xyce,
                    rules: dialect.into(),
                },
                SourceBreakpointContext::default(),
                &crate::abort_signal::NoAbort,
                usize::MAX,
            )
            .expect("unbounded breakpoint extraction");

            assert_delays_close(breakpoints.times(), expected);
        }
    }

    #[test]
    fn exponential_source_breakpoints_follow_dialect_policy() {
        let spec = crate::netlist::SourceSpec::Exp {
            v1: 0.0,
            v2: 10.0,
            td1: 3.0e-3,
            tau1: 10.0e-3,
            td2: 200.0e-3,
            tau2: 10.0e-3,
            timing_rule: Default::default(),
        };

        let mut xyce_breakpoints = BreakpointManager::new();
        Engine::add_source_spec_breakpoints(
            &mut xyce_breakpoints,
            &spec,
            BreakpointWindow {
                tstop: 300.0e-3,
                tstep_hint: 100.0e-6,
                timestep: TimestepPolicy::Xyce,
                rules: crate::engine::SpiceDialect::Xyce.into(),
            },
        );
        assert!(xyce_breakpoints.times().is_empty());

        for dialect in [
            crate::engine::SpiceDialect::BestAvailable,
            crate::engine::SpiceDialect::Ngspice,
        ] {
            let mut breakpoints = BreakpointManager::new();
            Engine::add_source_spec_breakpoints(
                &mut breakpoints,
                &spec,
                BreakpointWindow {
                    tstop: 300.0e-3,
                    tstep_hint: 100.0e-6,
                    timestep: crate::config::NumericalPolicy::legacy(dialect).timestep,
                    rules: dialect.into(),
                },
            );
            assert_delays_close(breakpoints.times(), &[3.0e-3, 200.0e-3]);
        }
    }

    /// `PULSE(0 1 1n 2n 3n)` fires once. Under RSpice's own rules the omitted
    /// PW is TSTOP, as QSPICE runs it, so the source rises and holds past the
    /// window: two breakpoints. Under RSPICE_SOURCE=LTSPICE the PW is 0, as
    /// LTspice 26 runs it, and the one-shot is a triangle: the delay and the
    /// two edge ends, then nothing, because the waveform is flat at V1 for
    /// the rest of the run.
    #[test]
    fn pulse_with_only_rise_and_fall_schedules_one_shot_breakpoints() {
        let spec = crate::netlist::SourceSpec::Pulse {
            v1: 0.0,
            v2: 1.0,
            delay: 1.0e-9,
            rise: 2.0e-9,
            fall: 3.0e-9,
            width: Value::NAN,
            period: Value::NAN,
            pulse_count: 0.0,
            width_defaults_to_zero: true,
            timing_rule: Default::default(),
        };
        let times = source_breakpoints(
            1.0e-21,
            &spec,
            20.0e-9,
            0.5e-9,
            crate::engine::SpiceDialect::BestAvailable,
        );
        assert_delays_close(&times, &[1.0e-9, 3.0e-9]);
        let times = source_breakpoints(
            1.0e-21,
            &spec,
            20.0e-9,
            0.5e-9,
            crate::netlist::SourceRules::new(
                crate::engine::SpiceDialect::BestAvailable,
                Some(crate::netlist::SourceSimulator::Ltspice),
            ),
        );
        assert_delays_close(&times, &[1.0e-9, 3.0e-9, 6.0e-9]);
    }

    /// An omitted PER is TSTOP, so a pulse with an authored PW fires once:
    /// QSPICE, LTspice 26, Xyce 7.10 and ngspice-47 all run it so, and the
    /// ngspice manual (section 4.1.1) states it. ngspice-46 repeated it every
    /// TR + PW + TF; `tests/ngspice/general/rtlinv.cir`, re-recorded with
    /// ngspice-47, pins the single pulse.
    #[test]
    fn pulse_with_authored_width_and_omitted_period_fires_once() {
        let times = source_breakpoints(
            1.0e-21,
            &pulse([0.0, 1.0, 1.0e-9, 2.0e-9, 3.0e-9, 4.0e-9, Value::NAN, 0.0]),
            20.0e-9,
            0.5e-9,
            crate::engine::SpiceDialect::BestAvailable,
        );
        // Edges at TD, +TR, +TR+PW, +TR+PW+TF; the next period would start at
        // TD + TSTOP, past the window.
        assert_delays_close(&times, &[1.0e-9, 3.0e-9, 7.0e-9, 10.0e-9]);
    }

    #[test]
    fn xyce_pulse_omitted_period_breakpoints_use_transient_stop_default() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0.0, 1.0, 10.0e-6, 1.0e-6, 1.0e-6, 100.0e-3, Value::NAN, 0.0]),
            400.0e-3,
            0.5e-6,
            crate::engine::SpiceDialect::Xyce,
        );
        assert_delays_close(&times, &[10.0e-6, 11.0e-6, 100.011e-3, 100.012e-3]);
    }

    #[test]
    fn xyce_explicit_zero_pulse_edges_do_not_gain_tstep_ramps() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0.0, 20.0, 0.0, 0.0, 0.0, 0.2, 0.4, 0.0]),
            0.8,
            0.02,
            crate::engine::SpiceDialect::Xyce,
        );
        assert_delays_close(&times, &[0.0, 0.2, 0.4, 0.6, 0.8]);
    }

    #[test]
    fn xyce_far_negative_pulse_delay_skips_historical_cycles() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-15);
        let spec = pulse([0.0, 1.0, -2_000_000.0, 0.0, 0.0, 0.25, 1.0, 0.0]);

        Engine::add_source_spec_breakpoints_with_pwl(
            &mut breakpoints,
            &spec,
            crate::circuit::PwlSnapshot::default(),
            BreakpointWindow {
                tstop: 2.0,
                tstep_hint: 0.1,
                timestep: TimestepPolicy::Xyce,
                rules: crate::engine::SpiceDialect::Xyce.into(),
            },
            SourceBreakpointContext::default(),
            &crate::abort_signal::NoAbort,
            64,
        )
        .expect("only in-range cycles should count toward the exact schedule");

        assert_delays_close(breakpoints.times(), &[0.0, 0.25, 1.0, 1.25, 2.0]);
    }

    #[test]
    fn xyce_fractional_period_includes_representable_final_cycle() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0.0, 1.0, 0.001, 0.0, 0.0, 0.0, 0.001, 0.0]),
            0.011,
            0.0001,
            crate::engine::SpiceDialect::Xyce,
        );
        assert_delays_close(
            &times,
            &[
                0.001, 0.002, 0.003, 0.004, 0.005, 0.006, 0.007, 0.008, 0.009, 0.010, 0.011,
            ],
        );
    }

    #[test]
    fn xyce_negative_pulse_period_has_no_nonnegative_edges() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0.0, 1.0, 0.0, 0.0, 0.0, 0.2, -0.4, 0.0]),
            0.8,
            0.02,
            crate::engine::SpiceDialect::Xyce,
        );
        assert!(times.is_empty());
    }

    /// The ngspice manual (section 4.1.1) defaults an omitted PER to TSTOP,
    /// and ngspice-47 fires the pulse once; ngspice-46 repeated it every
    /// TR + PW + TF.
    #[test]
    fn ngspice_pulse_omitted_period_breakpoints_use_transient_stop_default() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0.0, 1.0, 10.0e-6, 1.0e-6, 1.0e-6, 100.0e-3, Value::NAN, 0.0]),
            400.0e-3,
            0.5e-6,
            crate::engine::SpiceDialect::Ngspice,
        );
        assert_delays_close(&times, &[10.0e-6, 11.0e-6, 100.011e-3, 100.012e-3]);
    }

    /// A bounded train schedules the edges of the periods it runs for and
    /// nothing after: `NP = 2` over a 10 ms window is two cycles of edges,
    /// then a flat hold that needs no timestep placed in it.
    #[test]
    fn bounded_pulse_train_stops_scheduling_edges_after_its_last_period() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([-1.0, 1.0, 0.0, 1.0e-5, 1.0e-5, 5.0e-4, 1.0e-3, 2.0]),
            1.0e-2,
            2.0e-5,
            crate::engine::SpiceDialect::BestAvailable,
        );
        assert_delays_close(
            &times,
            &[
                0.0, 1.0e-5, 5.1e-4, 5.2e-4, 1.0e-3, 1.01e-3, 1.51e-3, 1.52e-3, 2.0e-3,
            ],
        );
    }

    #[test]
    fn advanced_pulse_schedule_is_bounded_by_the_last_finite_start() {
        let unit = 2.0_f64.powi(1023);
        let times = source_breakpoints(
            1e-15,
            &pulse([
                0.,
                1.,
                -0.5 * unit,
                unit / 8.,
                unit / 8.,
                0.375 * unit,
                unit,
                0.,
            ]),
            1.75 * unit,
            unit / 16.,
            crate::engine::SpiceDialect::BestAvailable,
        );
        assert_eq!(
            times,
            [0., 0.125, 0.5, 0.625, 1., 1.125, 1.5, 1.625].map(|x| x * unit)
        );
    }

    #[test]
    fn advanced_pulse_fall_keeps_both_clocks_after_a_large_advance() {
        let tick = 2.0_f64.powi(-42);
        let fall = 2.0_f64.powi(-50);
        for delay in [-1024.0, -3072.0] {
            let times = source_breakpoints(
                1.0e-25,
                &pulse([0.0, 1.0, delay, 0.5, fall, 1023.5 + tick, 2048.0, 0.0]),
                2.0 * tick,
                fall / 8.0,
                crate::engine::SpiceDialect::BestAvailable,
            );
            assert_eq!(times, [tick, tick + fall]);
        }
    }

    #[test]
    fn a_late_pulse_endpoint_does_not_schedule_an_extra_step() {
        let reset = 1.3_f64;
        let rise = 2.0 * (reset.next_up() - reset);
        let times = source_breakpoints(
            1e-21,
            &pulse([0., 1., 0., rise, 0.025, (0.1 - 0.025) - rise, 0.1, 0.]),
            1.31,
            0.001,
            crate::engine::SpiceDialect::BestAvailable,
        );
        assert_eq!(
            &times[times.partition_point(|&at| at < 1.29)..],
            &[reset, reset + rise]
        );
    }

    #[test]
    fn advanced_pulse_discards_edges_beyond_the_period_reset() {
        let times = source_breakpoints(
            1.0e-15,
            &pulse([0., 1., -1024., 0.125, 0.125, 1024., 1., 0.]),
            2.5,
            0.1,
            crate::engine::SpiceDialect::BestAvailable,
        );
        assert_delays_close(&times, &[0., 0.125, 1., 1.125, 2., 2.125]);
    }

    #[test]
    fn a_code_model_schedules_its_table_time_breakpoints() {
        use std::sync::Arc;

        // The table jumps at 1 ns, so its instance runs as a code model.
        let file = "rspice-breakpoints-test-table.txt";
        crate::xspice::register_data_file(file, "0 0\n1e-9 10\n1e-9 20\n2e-9 30\n3e-9 40\n")
            .expect("the table is registered");
        let instance = crate::xspice::XspiceInstance::new(
            "ATABLE",
            Arc::new(crate::xspice::models::FileSource),
            vec![crate::xspice::PortConnection::AnalogVector(vec![1])],
            &[],
            &[("file".to_string(), file.to_string())],
            &[],
            &[],
        )
        .expect("filesource instance constructs");
        let mut circuit = crate::circuit::CircuitData::new();
        circuit.add_xspice_instance(instance);

        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-21);
        Engine::collect_transient_source_breakpoints(
            &circuit,
            BreakpointWindow {
                tstop: 2.5e-9,
                tstep_hint: 1.0e-9,
                timestep: TimestepPolicy::Native,
                rules: crate::engine::SpiceDialect::BestAvailable.into(),
            },
            &mut breakpoints,
            &crate::abort_signal::NoAbort,
            usize::MAX,
            None,
        )
        .expect("bounded source breakpoint collection");

        crate::xspice::unregister_data_file(file).expect("the table is unregistered");

        // Every row up to the stop time, each time once.
        assert_delays_close(breakpoints.times(), &[0.0, 1.0e-9, 2.0e-9]);
    }

    #[test]
    fn a_line_schedules_every_wave_change_arrival_however_many() {
        // Past the 200,000 arrivals a run once stopped scheduling at.
        let count = 250_000;
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-18);
        let mut pending = Vec::new();
        for index in 0..count {
            Engine::schedule_dynamic_tline_breakpoint(
                &mut breakpoints,
                (index + 1) as Value * 1.0e-12,
                1.0,
                DynamicBreakpointSink {
                    pending_dynamic_breakpoints: &mut pending,
                },
            );
        }
        assert_eq!(pending.len(), count);
        assert_eq!(breakpoints.scheduled_len(), count);
        assert_eq!(pending.last(), Some(&(count as Value * 1.0e-12)));
    }
}
