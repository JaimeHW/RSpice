//! Physical arrival clocks come from accepted transport memory, independently
//! of the source breakpoint manager's approximate matching and restart policy.

use super::*;
use rspice_veriloga_runtime::transport_delay::DelayEventOrder;
use std::ops::ControlFlow;

/// Linear delay interpolation needs bounded curvature. BE, trapezoidal and
/// BDF2 integration require no derivative continuity above order two. A C2
/// physical input can therefore cross the ordinary adaptive grid; its stored
/// knot and interpolation-error control remain intact. Unknown provenance
/// never qualifies. Keep order-two events even during first-order restarts.
fn requires_tracking(order: DelayEventOrder) -> bool {
    !matches!(order, DelayEventOrder::AtLeast(n) if n >= 3)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine::transient) struct PhaseArrival {
    pub time: Value,
    pub device_index: usize,
    pub order: DelayEventOrder,
}

impl PhaseArrival {
    /// A delay shorter than the solver's floor delivers every event it carries
    /// within one floor of the point that launched it, and the event the
    /// landing launches in turn one floor later, for as long as the circuit
    /// passes events on: that run advances at the floor and is refused.
    pub(in crate::engine::transient) fn ensure_resolvable(
        self,
        circuit: &crate::CircuitData,
        accepted: Value,
        minimum: Value,
    ) -> Result<(), SimulationError> {
        let device = &circuit.bjts.devices[self.device_index];
        let delay = device.legacy_excess_phase_delay();
        if delay < minimum && self.time - accepted < minimum {
            return Err(SimulationError::Circuit(format!(
                "BJT '{}' phase arrival {:.17e} s follows accepted time {accepted:.17e} s after an excess-phase delay of {delay:.17e} s, shorter than the minimum step {minimum:.17e} s",
                device.name, self.time
            )));
        }
        Ok(())
    }
}

/// The clocks one device reads the incoming side of a landed event at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine::transient) struct IncomingClocks {
    pub value: Value,
    pub slope: Value,
}

/// Where a device reads its delayed current on the incoming side of an event
/// at `time` that serves every physical clock from `from` on.
///
/// Those clocks are one instant computed several ways, so an arrival of this
/// device's own can lie before `time`, by less than the interval the solver
/// can take. `time` is then already on the outgoing side of it: a jump read
/// there would act over the whole incoming interval, and a corner would lend
/// that interval the slope that follows it. The slope is therefore the one
/// before the device's first arrival of the run, and the value the one before
/// its first arrival that may jump. A continuous arrival has no other value to
/// read, so its value stays the one at `time`, the same on both sides of the
/// event, as a source corner's does. An arrival at `time` itself keeps the
/// sided read of its own clock.
pub(in crate::engine::transient) fn incoming_clocks(
    history: &rspice_veriloga_runtime::transport_delay::DelayBuffer,
    from: Value,
    time: Value,
) -> Result<IncomingClocks, String> {
    let mut clocks = IncomingClocks {
        value: time,
        slope: time,
    };
    let mut cursor = from.next_down().max(0.0);
    while let Some(arrival) = history.next_event_after(cursor)? {
        if arrival.time >= time {
            break;
        }
        if clocks.slope == time {
            clocks.slope = arrival.time;
        }
        if !matches!(arrival.order, DelayEventOrder::AtLeast(order) if order > 0) {
            clocks.value = arrival.time;
            break;
        }
        cursor = arrival.time;
    }
    Ok(clocks)
}

/// The first tracked arrival after `after`, a clock at or after the accepted
/// point `accepted`.
///
/// Queries are read-only, so a rejected trial or checkpoint continuation owns
/// the same arrival without copying a second queue. Ordinary interpolation
/// knots do not create deadlines or impose a timestep-at-most-delay cap.
pub(in crate::engine::transient) fn next(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    accepted: Value,
    after: Value,
    stop: Value,
    method: IntegrationMethod,
    abort: &dyn AbortSignal,
) -> Result<Option<PhaseArrival>, SimulationError> {
    // Exhaustive on purpose: a higher-order integrator must qualify its own
    // tracking cutoff before it can use this dispatcher.
    match method {
        IntegrationMethod::BackwardEuler
        | IntegrationMethod::Trapezoidal
        | IntegrationMethod::Gear2
        | IntegrationMethod::TrapGear => {}
    }
    let mut earliest: Option<PhaseArrival> = None;
    visit(circuit, history, accepted, after, stop, abort, |arrival| {
        if !requires_tracking(arrival.order) {
            return Ok(ControlFlow::Continue(()));
        }
        match &mut earliest {
            Some(previous) if previous.time == arrival.time => {
                previous.order = previous.order.merge(arrival.order);
            }
            previous if previous.is_none_or(|previous| arrival.time < previous.time) => {
                *previous = Some(arrival);
            }
            _ => {}
        }
        Ok(ControlFlow::Break(()))
    })?;
    Ok(earliest)
}

/// Every device's arrivals that an event at `time` serves: those from `from`,
/// the first physical clock of its run, to `time` itself, smooth ones
/// included. A tracked arrival between the accepted point and `from` was
/// stepped over, which the schedule never does.
pub(in crate::engine::transient) fn visit_landed(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    accepted: Value,
    from: Value,
    time: Value,
    abort: &dyn AbortSignal,
    mut landed: impl FnMut(PhaseArrival) -> Result<(), SimulationError>,
) -> Result<(), SimulationError> {
    visit(
        circuit,
        history,
        accepted,
        accepted,
        time,
        abort,
        |arrival| {
            if arrival.time >= from {
                landed(arrival)?;
            } else if requires_tracking(arrival.order) {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{}': incoming interval crossed an unprocessed physical delay event at {:.17e} s",
                    circuit.bjts.devices[arrival.device_index].name, arrival.time
                )));
            }
            Ok(ControlFlow::Continue(()))
        },
    )
}

/// Visit each device's arrivals after `after` and up to `stop`, in time order,
/// until the visitor is done with that device.
fn visit(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    accepted: Value,
    after: Value,
    stop: Value,
    abort: &dyn AbortSignal,
    mut visitor: impl FnMut(PhaseArrival) -> Result<ControlFlow<()>, SimulationError>,
) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    if !accepted.is_finite()
        || accepted < 0.0
        || !stop.is_finite()
        || stop < accepted
        || !(accepted..=stop).contains(&after)
    {
        return Err(SimulationError::Circuit(
            "GP phase arrival requires finite ordered transient times".into(),
        ));
    }
    if history.phase.len() != circuit.bjts.devices.len() {
        return Err(SimulationError::Circuit(
            "GP phase arrival history does not match the BJT population".into(),
        ));
    }
    for (index, (bjt, phase)) in circuit.bjts.devices.iter().zip(&history.phase).enumerate() {
        if index != 0 && index.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let refuse =
            |error| SimulationError::Circuit(format!("BJT '{}' phase arrival: {error}", bjt.name));
        let delay = bjt.legacy_excess_phase_delay();
        let Some(phase) = phase else {
            if delay != 0.0 {
                return Err(refuse("missing accepted transport history".to_owned()));
            }
            continue;
        };
        if !delay.is_finite() || delay <= 0.0 {
            return Err(refuse(
                "requires a finite positive nominal phase delay".to_owned(),
            ));
        }
        phase.validate_accepted_time(accepted).map_err(refuse)?;
        let current = phase
            .accepted_samples()
            .next_back()
            .expect("validated history")
            .1;
        let retained = phase
            .small_signal_delay(accepted, current, delay, None)
            .map_err(refuse)?;
        if retained.to_bits() != delay.to_bits() {
            return Err(refuse(
                "history belongs to a different nominal phase delay".to_owned(),
            ));
        }
        let mut cursor = after;
        // The buffer merges every contributor to one represented clock before
        // the visitor sees it. A known smooth event cannot hide an unknown or
        // rough event in the same group or a later group.
        while let Some(arrival) = phase.next_event_after(cursor).map_err(refuse)? {
            if arrival.time <= cursor {
                return Err(refuse(
                    "arrival does not advance the accepted clock".to_owned(),
                ));
            }
            if arrival.time > stop {
                break;
            }
            let arrival = PhaseArrival {
                time: arrival.time,
                device_index: index,
                order: arrival.order,
            };
            if visitor(arrival)?.is_break() {
                break;
            }
            cursor = arrival.time;
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
        }
    }
    Ok(())
}

/// Accepted transport samples must retain the time used in their equations.
pub(in crate::engine::transient) fn validate_clock(
    has_transport_history: bool,
    solved: Value,
    accepted: Value,
) -> Result<(), SimulationError> {
    if has_transport_history && solved.to_bits() != accepted.to_bits() {
        return Err(SimulationError::Circuit(
            "transport history cannot be relabelled after its transient solve".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
