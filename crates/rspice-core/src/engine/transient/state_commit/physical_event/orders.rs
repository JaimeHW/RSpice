//! Solver-owned continuity through second derivatives from physical causes.
//! No interpolation knot, approximate clock match or equal sampled slope
//! creates a certificate. C1/C2 constitutive charts bound the certificate at
//! order two/three; no tracking cutoff follows from this local classification.

use super::*;
use crate::engine::transient::source_events::{PhysicalSourceEvents, PhysicalSourceOwner};

pub(in crate::engine::transient) enum PhysicalEventOrders<'a> {
    /// The selected DC/IC history precedes the first outgoing transient
    /// point. Its waveform continuity is not a DC-to-transient certificate.
    Startup(Option<startup::OperatingPointStartup>),
    /// An independently justified declaration, retained for explicit event
    /// owners and their acceptance-contract tests.
    Declared(&'a [Option<DelayEventOrder>]),
    /// Schedule prepared for this circuit and the actual accepted clock.
    /// The incoming solution must have been solved on the left of this event.
    /// Startup requires its separate DC-to-transient transition owner.
    FromCauses {
        sources: &'a PhysicalSourceEvents,
        accepted_time: Value,
        /// The first physical clock this event serves, at or before its own
        /// time. The source, line and transport clocks from it to the event
        /// are one instant computed several ways
        /// (`numerics::integration::coincides_before`): the scheduler lands
        /// them all here and each is processed here as a cause.
        landing_from: Value,
        /// The longest step the solver may take, which bounds how much of a
        /// corner a step across its delayed arrival can cut off.
        longest_step: Value,
    },
}

/// Whether the interval `dt` from `accepted` ends at `time`. A step no shorter
/// than the solver's floor onto a point of its floor grid can miss the point
/// by the rounding of the two sums, one unit in the last place.
pub(super) fn interval_reaches(accepted: Value, dt: Value, time: Value) -> bool {
    let reached = accepted + dt;
    time - accepted == dt || (time.next_down()..=time.next_up()).contains(&reached)
}

pub(super) struct ClassifiedOrders {
    pub orders: Vec<Option<DelayEventOrder>>,
    pub continuous: bool,
    /// Set where the event is judged from its causes, and passes on only what
    /// it changed.
    pub passage: Option<Passage>,
}

/// What an event has to do to a device's forward current to reach its
/// collector as an event of its own.
///
/// Every device's input is part of the one circuit an event disturbs, so
/// without a test each arrival is an event that arrives again one delay later,
/// for the rest of the run, long after what it carries has shrunk below any
/// tolerance: a transmission line's reflections are judged the same way
/// (`TransmissionLine::event_launches`).
#[derive(Clone, Copy)]
pub(super) struct Passage {
    /// Whether the run holds more than curvature that has been delayed once:
    /// a source or line event, or an arrival with a jump or a corner.
    fresh: bool,
    longest_step: Value,
}

impl Passage {
    /// Whether an event of `order` that moved a forward current of magnitude
    /// `scale` by `jump` in value and by `turn` in slope is one the delayed
    /// current has to land on. A step across the arrival takes the current for
    /// a straight line, so it is wrong by the jump, or by a quarter of what
    /// the turn moves over the longest step. A jump has to exceed what the
    /// current is itself held to; a turn, like any other error of that
    /// straight line, also what its junction voltage is
    /// (`PhaseInterpolationBudget`). An event certified smoother than a corner
    /// carries only curvature, which step control measures wherever it starts:
    /// it is passed on where it first appears and not again.
    pub(super) fn launches(
        self,
        order: DelayEventOrder,
        scale: Value,
        jump: Value,
        turn: Value,
        tolerance: bjt::interpolation::PhaseInterpolationTolerance,
    ) -> bool {
        if smoother_than_a_corner(order) {
            return self.fresh;
        }
        let current = tolerance.reltol * scale + tolerance.abstol;
        !(jump.abs() <= current
            && 0.25 * turn.abs() * self.longest_step <= current.max(tolerance.input_referred))
    }
}

fn smoother_than_a_corner(order: DelayEventOrder) -> bool {
    matches!(order, DelayEventOrder::AtLeast(n) if n > 1)
}

fn continuous(order: DelayEventOrder) -> bool {
    matches!(order, DelayEventOrder::AtLeast(n) if n > 0)
}

fn current_order(
    order: DelayEventOrder,
    coupling: charge_event::CurrentJumpCoupling,
) -> DelayEventOrder {
    if coupling == charge_event::CurrentJumpCoupling::Cancels {
        // This current is absent from the algebraic jump constraints. Its
        // value, rather than its derivative, enters the coordinate-rate
        // equations. The regular constrained system therefore gains one
        // continuity order. Unknown provenance certifies only finite values.
        match order {
            DelayEventOrder::AtLeast(n) => DelayEventOrder::AtLeast(n.saturating_add(1)),
            DelayEventOrder::Unknown => DelayEventOrder::AtLeast(1),
        }
    } else {
        order
    }
}

fn matching_slopes(left: Option<Value>, right: Option<Value>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if left.is_finite() && left == right)
}

pub(super) fn classify(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    step: &PhysicalEventStep<'_>,
    sampler: &PreparedEventCircuit<'_>,
    topology: &charge_event::ChargeEventTopology,
    abort: &dyn AbortSignal,
) -> Result<ClassifiedOrders, SimulationError> {
    if let PhysicalEventOrders::Startup(operating_point) = &step.phase_events {
        // An unchanged autonomous equilibrium extends its constant prehistory.
        // Inventing a time-zero discontinuity here creates a false delay
        // arrival and reprojects that equilibrium after each transport time.
        // Only the separately authenticated OP/forcing contract can omit it.
        return Ok(ClassifiedOrders {
            orders: sampler
                .models()
                .iter()
                .map(|model| {
                    (model.legacy_excess_phase_delay() != 0.0
                        && !operating_point
                            .as_ref()
                            .is_some_and(|point| point.stationary))
                    .then_some(DelayEventOrder::AtLeast(0))
                })
                .collect(),
            continuous: false,
            passage: None,
        });
    }
    if let PhysicalEventOrders::Declared(orders) = &step.phase_events {
        if orders.len() != circuit.bjts.len() {
            return Err(failure("invalid physical event population"));
        }
        return Ok(ClassifiedOrders {
            orders: orders.to_vec(),
            continuous: false,
            passage: None,
        });
    }
    let PhysicalEventOrders::FromCauses {
        sources,
        accepted_time,
        landing_from,
        longest_step,
    } = &step.phase_events
    else {
        unreachable!()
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
    let mut has_unknown = false;
    let mut fresh = false;
    // Smooth B-equations have identical sides at fixed coordinates. Nodal
    // voltage/current dependence belongs to F and its Jacobian; switched/stateful
    // providers still need their own event causes and certificates.
    let mut invariant = circuit.behavioral_sources.has_smooth_physical_equations();
    // A C1 constitutive chart has continuous rate-system coefficients at
    // fixed coordinates. With continuous forcing in that regular system,
    // its coordinate rates and the GP input's first derivative are continuous.
    // For a C2 chart, differentiating once more has continuous coefficients
    // and forcing when the inputs have the required derivative continuity.
    // The model and represented source audits below bound that second step.
    let mut propagated = DelayEventOrder::AtLeast(3);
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
            has_unknown |= event.order == DelayEventOrder::Unknown;
            fresh = true;
            match event.owner {
                PhysicalSourceOwner::Voltage(index) => {
                    if index >= circuit.voltage_sources.len() {
                        return Err(failure("physical voltage source owner is absent"));
                    }
                    invariant &= continuous(event.order);
                    propagated = propagated.merge(event.order);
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
                    propagated = propagated.merge(current_order(event.order, coupling));
                }
            }
        }
        clock = time;
    }
    bjt::arrival::visit_landed(
        circuit,
        history,
        *accepted_time,
        *landing_from,
        step.time,
        abort,
        |event| {
            has_cause = true;
            has_unknown |= event.order == DelayEventOrder::Unknown;
            fresh |= !smoother_than_a_corner(event.order);
            let (p, n) = sampler.models()[event.device_index]
                .legacy_forward_transport_nodes()
                .ok_or_else(|| failure("physical GP arrival has no current port"))?;
            let coupling = topology.current_jump_coupling(p, n)?;
            invariant &=
                continuous(event.order) || coupling == charge_event::CurrentJumpCoupling::Cancels;
            propagated = propagated.merge(current_order(event.order, coupling));
            Ok(())
        },
    )?;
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
            has_unknown = true;
            fresh = true;
            invariant = false;
            propagated = propagated.merge(DelayEventOrder::Unknown);
        }
    }
    if !has_cause {
        return Err(failure(
            "no physical source or delay cause at the requested clock",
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
        // Represented derivatives can downgrade a cause's certificate, but
        // equal derivatives alone never raise its declared continuity order.
        if !matching_slopes(
            table.time_derivative_at_on_side(index, step.time, 1, SourceTimeSide::LeftLimit),
            table.time_derivative_at_on_side(index, step.time, 1, SourceTimeSide::RightLimit),
        ) {
            propagated = propagated.merge(DelayEventOrder::AtLeast(1));
        } else if !matching_slopes(
            table.time_derivative_at_on_side(index, step.time, 2, SourceTimeSide::LeftLimit),
            table.time_derivative_at_on_side(index, step.time, 2, SourceTimeSide::RightLimit),
        ) {
            propagated = propagated.merge(DelayEventOrder::AtLeast(2));
        }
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
            propagated = propagated.merge(current_order(DelayEventOrder::AtLeast(0), coupling));
        } else if !matching_slopes(
            table.time_derivative_at_on_side(index, step.time, 1, SourceTimeSide::LeftLimit),
            table.time_derivative_at_on_side(index, step.time, 1, SourceTimeSide::RightLimit),
        ) {
            propagated = propagated.merge(current_order(DelayEventOrder::AtLeast(1), coupling));
        } else if coupling == charge_event::CurrentJumpCoupling::Present
            && !matching_slopes(
                table.time_derivative_at_on_side(index, step.time, 2, SourceTimeSide::LeftLimit),
                table.time_derivative_at_on_side(index, step.time, 2, SourceTimeSide::RightLimit),
            )
        {
            propagated = propagated.merge(DelayEventOrder::AtLeast(2));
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
        if matches!(propagated, DelayEventOrder::AtLeast(n) if n > 2)
            && !model.legacy_event_locally_c2(step.incoming)
        {
            propagated = propagated.merge(DelayEventOrder::AtLeast(2));
        }
    }
    for diode in &circuit.diodes.devices {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        invariant &= diode.physical_event_locally_c2(diode.terminal_voltage(step.incoming));
    }
    let order = if invariant {
        match propagated {
            DelayEventOrder::AtLeast(n) => DelayEventOrder::AtLeast(n.clamp(1, 3)),
            DelayEventOrder::Unknown => DelayEventOrder::AtLeast(1),
        }
    } else if has_unknown {
        DelayEventOrder::Unknown
    } else {
        DelayEventOrder::AtLeast(0)
    };
    Ok(ClassifiedOrders {
        // Any GP input can depend on the event; what it did to each of them
        // decides which retain it (`Passage`).
        orders: sampler
            .models()
            .iter()
            .map(|model| (model.legacy_excess_phase_delay() != 0.0).then_some(order))
            .collect(),
        continuous: invariant,
        passage: Some(Passage {
            fresh,
            longest_step: *longest_step,
        }),
    })
}
