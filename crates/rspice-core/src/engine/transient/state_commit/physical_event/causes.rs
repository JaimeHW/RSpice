//! What happens at a physical event, and whether it leaves every coordinate
//! of the circuit where it was.

use super::*;
use crate::engine::transient::source_events::{PhysicalSourceEvents, PhysicalSourceOwner};
use rspice_veriloga_runtime::transport_delay::DelayEventOrder;

pub(in crate::engine::transient) enum PhysicalEventCauses<'a> {
    /// The selected DC/IC history precedes the first outgoing transient
    /// point. Its waveform continuity is not a DC-to-transient certificate.
    Startup { from_operating_point: bool },
    /// The boundary between two periods of a steady state.
    PeriodBoundary,
    /// The source and line events of a schedule prepared for this circuit and
    /// the actual accepted clock. The incoming solution must have been solved
    /// on the left of this event.
    Scheduled {
        sources: &'a PhysicalSourceEvents,
        accepted_time: Value,
        /// The first physical clock this event serves, at or before its own
        /// time. The source and line clocks from it to the event are one
        /// instant computed several ways
        /// (`numerics::integration::coincides_before`): the scheduler lands
        /// them all here and each is processed here as a cause.
        landing_from: Value,
    },
}

/// Whether the interval `dt` from `accepted` ends at `time`. A step no shorter
/// than the solver's floor onto a point of its floor grid can miss the point
/// by the rounding of the two sums, one unit in the last place.
pub(super) fn interval_reaches(accepted: Value, dt: Value, time: Value) -> bool {
    let reached = accepted + dt;
    time - accepted == dt || (time.next_down()..=time.next_up()).contains(&reached)
}

fn continuous(order: DelayEventOrder) -> bool {
    matches!(order, DelayEventOrder::AtLeast(n) if n > 0)
}

/// Whether the causes of a scheduled event leave every coordinate of the state
/// where it was. A wave arriving on a line can always carry a jump.
pub(super) fn keep_every_value(
    circuit: &crate::CircuitData,
    step: &PhysicalEventStep<'_>,
    sampler: &PreparedEventCircuit<'_>,
    topology: &charge_event::ChargeEventTopology,
    abort: &dyn AbortSignal,
) -> Result<bool, SimulationError> {
    let PhysicalEventCauses::Scheduled {
        sources,
        accepted_time,
        landing_from,
    } = &step.causes
    else {
        return Ok(false);
    };
    // The run of coincident clocks ending at the event is processed here; any
    // earlier one in the incoming interval was skipped.
    let lands_here = |time: Value| time >= *landing_from;
    if step.time == 0.0 {
        return Err(failure(
            "startup events require the DC-to-transient transition owner",
        ));
    }
    if !accepted_time.is_finite()
        || *accepted_time < 0.0
        || *accepted_time >= *landing_from
        || *landing_from > step.time
        || !interval_reaches(*accepted_time, step.dt, step.time)
    {
        return Err(failure("invalid accepted clock for physical event causes"));
    }
    let mut has_cause = false;
    // Smooth B-equations have identical sides at fixed coordinates. Nodal
    // voltage/current dependence belongs to F and its Jacobian; switched/stateful
    // providers still need their own event causes and certificates.
    let mut invariant = circuit.behavioral_sources.has_smooth_physical_equations();
    let mut clock = *accepted_time;
    while let Some(time) = sources.next_after(clock, step.time)? {
        if !lands_here(time) {
            return Err(failure(
                "incoming interval crossed an unprocessed physical source event",
            ));
        }
        for event in sources.at(time)? {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            has_cause = true;
            match event.owner {
                PhysicalSourceOwner::Voltage(index) => {
                    if index >= circuit.voltage_sources.len() {
                        return Err(failure("physical voltage source owner is absent"));
                    }
                    invariant &= continuous(event.order);
                }
                PhysicalSourceOwner::Current(index) => {
                    let table = &circuit.current_sources;
                    if index >= table.len() {
                        return Err(failure("physical current source owner is absent"));
                    }
                    let coupling = topology
                        .current_jump_coupling(table.node_pos[index], table.node_neg[index])?;
                    invariant &= continuous(event.order)
                        || coupling == charge_event::CurrentJumpCoupling::Cancels;
                }
            }
        }
        clock = time;
    }
    for line in &circuit.tlines {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if let Some(time) = line
            .next_history_event_arrival_after(*accepted_time)
            .map_err(failure)?
            && time <= step.time
        {
            if !lands_here(time) {
                return Err(failure(
                    "incoming interval crossed an unprocessed transmission-line event",
                ));
            }
            has_cause = true;
            invariant = false;
        }
    }
    if !has_cause {
        return Err(failure(
            "no physical source or line cause at the requested clock",
        ));
    }
    // The certificate uses source declarations AND their represented
    // sides. A stale/mismatched schedule or a rounded discontinuity may
    // downgrade a declaration, never upgrade it from numerical equality.
    for index in 0..circuit.voltage_sources.len() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let table = &circuit.voltage_sources;
        invariant &= table.transient_value_at_on_side(index, step.time, SourceTimeSide::LeftLimit)
            == table.transient_value_at_on_side(index, step.time, SourceTimeSide::RightLimit);
    }
    for index in 0..circuit.current_sources.len() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let table = &circuit.current_sources;
        let coupling =
            topology.current_jump_coupling(table.node_pos[index], table.node_neg[index])?;
        if table.value_at_time_on_side(index, step.time, SourceTimeSide::LeftLimit)
            != table.value_at_time_on_side(index, step.time, SourceTimeSide::RightLimit)
        {
            invariant &= coupling == charge_event::CurrentJumpCoupling::Cancels;
        }
    }
    // Every admitted nonlinear F/Q law must be C1 in a neighborhood of
    // the fixed coordinates. The two physical solves then establish local
    // rank and audit the same jump constraints at their incoming limit.
    for model in sampler.models() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        invariant &= model.legacy_event_locally_c1(step.incoming);
    }
    for diode in &circuit.diodes.devices {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        invariant &= diode.physical_event_locally_c2(diode.terminal_voltage(step.incoming));
    }
    Ok(invariant)
}
