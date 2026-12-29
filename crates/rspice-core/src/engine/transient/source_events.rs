//! Exact source-root clocks and conservative continuity declarations.
//! This schedule has no controller tolerance or consumed cursor. Rejection
//! and checkpoint continuation query the same immutable source ownership.

use super::*;
use crate::circuit::{SourceTimeBasis, SourceTimeSide, VoltageSources};
use crate::netlist::{SourceRules, SourceSpec};
use breakpoints::{SourceBreakpointContext, SourceBreakpointGeometry, SourceClockSink};
use rspice_veriloga_runtime::transport_delay::DelayEventOrder;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::engine) enum PhysicalSourceOwner {
    Voltage(usize),
    Current(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine) struct PhysicalSourceEvent {
    pub time: Value,
    pub owner: PhysicalSourceOwner,
    pub order: DelayEventOrder,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::engine) struct PhysicalSourceEvents {
    events: Vec<PhysicalSourceEvent>,
}

fn failure(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("physical source events: {}", message.into()))
}

impl PhysicalSourceEvents {
    pub(in crate::engine) fn retained_values(&self) -> usize {
        self.events.len().saturating_mul(
            std::mem::size_of::<PhysicalSourceEvent>().div_ceil(std::mem::size_of::<Value>()),
        )
    }

    pub(in crate::engine) fn at(
        &self,
        time: Value,
    ) -> Result<&[PhysicalSourceEvent], SimulationError> {
        if !time.is_finite() || time < 0.0 {
            return Err(failure("invalid event query time"));
        }
        let first = self.events.partition_point(|event| event.time < time);
        let end = self.events.partition_point(|event| event.time <= time);
        Ok(&self.events[first..end])
    }

    pub(in crate::engine) fn next_after(
        &self,
        time: Value,
        stop: Value,
    ) -> Result<Option<Value>, SimulationError> {
        if !time.is_finite() || time < 0.0 || !stop.is_finite() || stop < time {
            return Err(failure("invalid event query interval"));
        }
        Ok(self
            .events
            .get(self.events.partition_point(|event| event.time <= time))
            .map(|event| event.time)
            .filter(|&next| next <= stop))
    }
}

/// Positive finite times have the same bit and numeric ordering. Canonicalize
/// zero, deduplicate exact clocks only, and refuse before exceeding capacity.
struct ExactClocks {
    times: BTreeSet<u64>,
    maximum: usize,
    overflow: bool,
    minimum: Value,
}

impl SourceClockSink for ExactClocks {
    fn insert_clock(&mut self, time: Value) {
        if time < self.minimum {
            return;
        }
        let bits = if time == 0.0 { 0 } else { time.to_bits() };
        if self.times.contains(&bits) {
            return;
        }
        if self.times.len() >= self.maximum {
            self.overflow = true;
        } else {
            self.times.insert(bits);
        }
    }
    fn clock_count(&self) -> usize {
        self.times.len().saturating_add(usize::from(self.overflow))
    }
    fn minimum_clock(&self) -> Value {
        self.minimum
    }
}

fn activation(spec: &SourceSpec, basis: SourceTimeBasis, rules: SourceRules) -> Value {
    match spec {
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::RfPort { inner, .. }
        | SourceSpec::DcTransient {
            transient: inner, ..
        }
        | SourceSpec::AcTransient {
            transient: inner, ..
        }
        | SourceSpec::DcAcTransient {
            transient: inner, ..
        } => activation(inner, basis, rules),
        // A PWL table the dialect does not zero before TD is only shifted by
        // it: every shifted knot from t = 0 on is one of its clocks.
        SourceSpec::Pwl { delay, .. } | SourceSpec::PwlFile { delay, .. }
            if VoltageSources::pwl_is_zero_before_delay(rules.dialect) =>
        {
            delay.max(0.0)
        }
        SourceSpec::Pulse { delay, .. } => delay.max(0.0),
        SourceSpec::Exp { timing_rule, .. } => {
            let (rise, _, fall, _) =
                VoltageSources::resolve_exp_timing_on_basis(spec, basis, rules)
                    .expect("EXP source");
            timing_rule.first_edge(rise, fall).max(0.0)
        }
        SourceSpec::ExpTrain(train) => train.first_edge().max(0.0),
        SourceSpec::Prbs(prbs) => prbs.timing().delay.max(0.0),
        _ => 0.0,
    }
}

/// A structural C0 certificate away from activation, rather than one inferred
/// from equal samples. A zero bound is valid for other finite native waveforms; no higher order or
/// absence of an event is inferred. Refine these conservative bounds only
/// with a corresponding analytic argument, especially for repeat seams.
fn continuous(
    spec: &SourceSpec,
    basis: SourceTimeBasis,
    rules: SourceRules,
    stop: Value,
    abort: &dyn AbortSignal,
) -> Result<bool, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    Ok(match spec {
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::RfPort { inner, .. }
        | SourceSpec::DcTransient {
            transient: inner, ..
        }
        | SourceSpec::AcTransient {
            transient: inner, ..
        }
        | SourceSpec::DcAcTransient {
            transient: inner, ..
        } => return continuous(inner, basis, rules, stop, abort),
        SourceSpec::Dc(_)
        | SourceSpec::Ac { .. }
        | SourceSpec::DcAc { .. }
        | SourceSpec::MultiTone(_) => true,
        SourceSpec::Sin {
            frequency,
            delay,
            cycles,
            timing_rule,
            ..
        } => {
            // A signed or sub-tick burst can jump straight to its final
            // phase on the activation clock.
            let frequency = VoltageSources::resolve_sin_frequency_with_dialect(
                *frequency,
                basis.tstep,
                basis.tstop,
                rules,
            );
            VoltageSources::sin_burst_duration(*cycles, frequency, *timing_rule)
                .is_none_or(|duration| delay + duration > *delay)
        }
        // A positive duration can disappear when added to an edge clock.
        // Use this run's horizon, since a restart can extend beyond the
        // original TSTOP that still supplies the waveform defaults.
        SourceSpec::Prbs(prbs) => {
            let timing = prbs.timing();
            timing.rise.min(timing.fall) > (stop.next_up() - stop) * 0.5
        }
        SourceSpec::Pulse { pulse_count, .. } => {
            let (_, rise, fall, width, period) =
                VoltageSources::resolve_source_pulse_timing_with_defaults(
                    spec,
                    basis.tstep.max(1e-18),
                    basis.tstop.max(1e-18),
                    rules,
                )
                .expect("PULSE source");
            let spacing = stop.next_up() - stop;
            let resolved_rise = rise.is_finite() && rise > spacing * 0.5;
            if VoltageSources::pulse_holds_v2(spec) {
                return Ok(resolved_rise);
            }
            // The fall's two offsets are each added to the cycle clock.
            // They can coincide either before or after that translation.
            let plateau = rise + width;
            resolved_rise
                && (plateau + fall) - plateau > spacing
                && width >= 0.0
                && [fall, width].into_iter().all(Value::is_finite)
                && (!period.is_finite() || period == 0.0 || period >= rise + width + fall)
                && (*pulse_count <= 0.0 || pulse_count.fract() == 0.0)
        }
        SourceSpec::Pwl {
            points,
            delay,
            repeat_from,
        } => {
            if !delay.is_finite()
                || repeat_from.is_some()
                || !points.first().is_some_and(|&(time, _)| time >= 0.0)
            {
                return Ok(false);
            }
            let mut previous = None;
            for (index, &(time, value)) in points.iter().enumerate() {
                if index.is_multiple_of(1024) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let clock = time + delay;
                if !clock.is_finite()
                    || !value.is_finite()
                    || previous.is_some_and(|old| old >= clock)
                {
                    return Ok(false);
                }
                previous = Some(clock);
            }
            true
        }
        SourceSpec::Exp { timing_rule, .. } => {
            let (first, rise, second, fall) =
                VoltageSources::resolve_exp_timing_on_basis(spec, basis, rules)
                    .expect("EXP source");
            timing_rule.first_edge(first, second) <= second
                && rise.is_finite()
                && rise > 0.0
                && fall.is_finite()
                && fall > 0.0
        }
        // File transformations, pattern/repeat seams and switched carriers
        // retain order zero until their own structural continuity is certified.
        SourceSpec::PwlFile { .. }
        | SourceSpec::ExpTrain(_)
        | SourceSpec::Pat { .. }
        | SourceSpec::Sffm { .. }
        | SourceSpec::Am { .. }
        | SourceSpec::TrNoise { .. }
        | SourceSpec::TrRandom { .. } => false,
    })
}

/// A nonzero first PWL value jumps when the waveform activates, under a
/// dialect that holds the table at 0 until TD; elsewhere the table holds its
/// first value from t = 0 and nothing jumps there. That initial boundary does
/// not reduce the continuity of later, distinct knots.
fn pwl_jumps_at_activation(spec: &SourceSpec, rules: SourceRules) -> bool {
    match spec {
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::RfPort { inner, .. }
        | SourceSpec::DcTransient {
            transient: inner, ..
        }
        | SourceSpec::AcTransient {
            transient: inner, ..
        }
        | SourceSpec::DcAcTransient {
            transient: inner, ..
        } => pwl_jumps_at_activation(inner, rules),
        SourceSpec::Pwl { points, .. } => {
            VoltageSources::pwl_is_zero_before_delay(rules.dialect)
                && points.first().is_some_and(|&(_, value)| value != 0.0)
        }
        _ => false,
    }
}

/// Avoid companion columns for ordinary sources whose waveform is
/// continuous from time zero. Check actual limits only on landed clocks.
pub(super) fn may_jump(
    circuit: &crate::CircuitData,
    stop: Value,
    abort: &dyn AbortSignal,
) -> Result<bool, SimulationError> {
    if circuit.voltage_sources.is_empty() && circuit.current_sources.is_empty() {
        return Ok(false);
    }
    let (basis, rules) = circuit.independent_source_event_basis().map_err(failure)?;
    for spec in circuit
        .voltage_sources
        .source_specs
        .iter()
        .chain(&circuit.current_sources.source_specs)
        .flatten()
    {
        if !continuous(spec, basis, rules, stop, abort)? || activation(spec, basis, rules) > 0.0 {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Engine {
    /// Only an actual source jump can force a capacitor impulse after
    /// startup. Leave ordinary nonlinear RC runs on the adaptive path.
    pub(super) fn nonlinear_charge_events(
        circuit: &crate::CircuitData,
        initial_solution: Option<&[Value]>,
        stop: Value,
        limits: &crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Option<PhysicalSourceEvents>, SimulationError> {
        use charge_event::circuit::PreparedEventCircuit;
        let vs = &circuit.voltage_sources;
        if circuit.capacitors.is_empty()
            || vs.is_empty()
            || PreparedEventCircuit::supports_linear_events(circuit)
        {
            return Ok(None);
        }
        let (basis, rules) = circuit.independent_source_event_basis().map_err(failure)?;
        for (i, spec) in vs.source_specs.iter().enumerate() {
            let Some(spec) = spec else { continue };
            if continuous(spec, basis, rules, stop, abort)? {
                let time = activation(spec, basis, rules);
                let value = |side| vs.transient_value_at_on_side(i, time, side);
                if time > stop
                    || (time == 0. && !pwl_jumps_at_activation(spec, rules))
                    || value(SourceTimeSide::LeftLimit) == value(SourceTimeSide::RightLimit)
                {
                    continue;
                }
            }
            // Without a C/V loop even a long discontinuous waveform needs
            // no extra exact event storage or second set of source clocks.
            if !PreparedEventCircuit::needs_charge_events(circuit, None, abort)? {
                return Ok(None);
            }
            let roots = Self::collect_physical_source_events(circuit, stop, limits, abort)?;
            let mut jumps = vec![false; vs.len()];
            let mut equations = None;
            for (index, event) in roots.events.iter().enumerate() {
                if index.is_multiple_of(1024) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if let PhysicalSourceOwner::Voltage(i) = event.owner
                    && !jumps[i]
                    && event.order == DelayEventOrder::AtLeast(0)
                {
                    let value = |side| vs.transient_value_at_on_side(i, event.time, side);
                    // At t=0 a dialect may give a PWL table a synthetic
                    // zero left limit even if UIC has already charged the
                    // capacitor. Before refusing an unsupported transition,
                    // check the actual initial voltage. A resume has already
                    // passed startup. Keep the full event owner where it can
                    // also account for other changes in the initial state.
                    let incoming = if event.time == 0.0
                        && !*equations.get_or_insert_with(|| {
                            PreparedEventCircuit::has_event_equations(circuit)
                        }) {
                        let Some(solution) = initial_solution else {
                            continue;
                        };
                        Self::solution_node_voltage(solution, vs.node_pos[i])
                            - Self::solution_node_voltage(solution, vs.node_neg[i])
                    } else {
                        value(SourceTimeSide::LeftLimit)
                    };
                    jumps[i] = incoming != value(SourceTimeSide::RightLimit);
                }
            }
            return Ok((jumps.contains(&true)
                && PreparedEventCircuit::needs_charge_events(circuit, Some(&jumps), abort)?)
            .then_some(roots));
        }
        Ok(None)
    }

    pub(super) fn collect_physical_source_events(
        circuit: &crate::CircuitData,
        stop: Value,
        limits: &crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<PhysicalSourceEvents, SimulationError> {
        Self::collect_selected_physical_source_events(circuit, stop, None, limits, abort)
    }

    /// Selection occurs before clock enumeration, so a multirate analysis
    /// does not allocate or march the unselected RF carrier's edge train.
    pub(in crate::engine) fn collect_selected_physical_source_events(
        circuit: &crate::CircuitData,
        stop: Value,
        selected: Option<&BTreeSet<String>>,
        limits: &crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<PhysicalSourceEvents, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if !stop.is_finite() || stop < 0.0 {
            return Err(failure("invalid stop time"));
        }
        if circuit.voltage_sources.is_empty() && circuit.current_sources.is_empty() {
            return Ok(PhysicalSourceEvents::default());
        }
        let (basis, rules) = circuit.independent_source_event_basis().map_err(failure)?;
        let mut events = Vec::new();
        // Preserve storage indices even when DC-only entries have no SourceSpec.
        let voltage = circuit
            .voltage_sources
            .source_specs
            .iter()
            .enumerate()
            .filter_map(|(index, spec)| spec.as_ref().map(|_| index))
            .zip(circuit.voltage_sources.transient_specs_named_with_pwl())
            .map(|(index, entry)| (PhysicalSourceOwner::Voltage(index), entry));
        let current = circuit
            .current_sources
            .source_specs
            .iter()
            .enumerate()
            .filter_map(|(index, spec)| spec.as_ref().map(|_| index))
            .zip(circuit.current_sources.transient_specs_named_with_pwl())
            .map(|(index, entry)| (PhysicalSourceOwner::Current(index), entry));
        let expected = circuit
            .voltage_sources
            .source_specs
            .iter()
            .chain(&circuit.current_sources.source_specs)
            .filter(|spec| spec.is_some())
            .count();
        let mut seen = 0;
        // Bound logical event records and temporary keys before allocation.
        // This is not a measurement of allocator/B-tree backend heap overhead.
        let words =
            std::mem::size_of::<PhysicalSourceEvent>().div_ceil(std::mem::size_of::<Value>()) + 1;
        let maximum = limits.max_result_values / words;
        for (owner, (name, spec, waveform)) in voltage.chain(current) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            seen += 1;
            if selected.is_some_and(|names| !names.contains(&name.to_ascii_lowercase())) {
                continue;
            }
            let remaining = maximum.saturating_sub(events.len());
            let mut clocks = ExactClocks {
                times: BTreeSet::new(),
                maximum: remaining,
                overflow: false,
                minimum: activation(spec, basis, rules),
            };
            Self::add_source_spec_breakpoints_with_pwl(
                &mut clocks,
                spec,
                waveform,
                BreakpointWindow {
                    tstop: stop,
                    tstep_hint: basis.tstep,
                    rules,
                    // ExactPhysicalEvents bypasses all controller-specific scheduling.
                    timestep: TimestepPolicy::Native,
                },
                SourceBreakpointContext {
                    basis: Some(basis),
                    geometry: SourceBreakpointGeometry::ExactPhysicalEvents,
                },
                abort,
                remaining,
            )?;
            let base_order = u32::from(continuous(spec, basis, rules, stop, abort)?);
            let initial_jump = pwl_jumps_at_activation(spec, rules);
            let activation_time = clocks.minimum;
            for (ordinal, bits) in clocks.times.into_iter().enumerate() {
                if ordinal.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let time = Value::from_bits(bits);
                let value = |side| match owner {
                    PhysicalSourceOwner::Voltage(index) => circuit
                        .voltage_sources
                        .transient_value_at_on_side(index, time, side),
                    PhysicalSourceOwner::Current(index) => circuit
                        .current_sources
                        .value_at_time_on_side(index, time, side),
                };
                let left = value(SourceTimeSide::LeftLimit);
                let right = value(SourceTimeSide::RightLimit);
                if !left.is_finite() || !right.is_finite() {
                    return Err(failure(format!(
                        "source '{name}' has nonfinite limits at {time:.17e}"
                    )));
                }
                // A collapsed represented ramp can have unequal limits even
                // when its authored curve is continuous. Never publish an
                // inconsistent positive bound for that represented event.
                let order = DelayEventOrder::AtLeast(
                    if left == right && (!initial_jump || time > activation_time) {
                        base_order
                    } else {
                        0
                    },
                );
                events.push(PhysicalSourceEvent { time, owner, order });
            }
        }
        if seen != expected {
            return Err(failure("unaligned source waveform storage"));
        }
        events.sort_by(|a, b| a.time.total_cmp(&b.time).then(a.owner.cmp(&b.owner)));
        Ok(PhysicalSourceEvents { events })
    }
}

#[cfg(test)]
mod tests;
