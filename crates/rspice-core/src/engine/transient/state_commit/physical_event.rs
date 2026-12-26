//! Accepted finite device histories at an instantaneous charge/flux event.
//! The incoming electrical limit is supplied by its independent solve. No
//! impulse is divided by an integration timestep to construct these values.

use super::*;
use crate::circuit::SourceTimeSide;
use crate::engine::transient::source_events::{PhysicalSourceEvents, PhysicalSourceOwner};
use charge_event::circuit::{EventPhase, PreparedEventCircuit};
pub(super) mod diodes;
mod impulses;
mod integration;
mod linear;
mod lines;
mod orders;
mod periodic;
mod startup;
pub(in crate::engine::transient) use impulses::PhysicalDeviceImpulses;
pub(in crate::engine::transient) use orders::PhysicalEventOrders;
pub(in crate::engine::transient) use startup::PhysicalStartupTargets;

pub(in crate::engine::transient) struct PhysicalEventStep<'a> {
    pub diode_history: &'a DiodeTransientHistory,
    pub incoming: &'a [Value],
    /// The independently converged incoming interval's history operator.
    /// It supplies a reference only at a certified continuous event with
    /// unchanged forcing; original physical KCL/flux audits remain decisive.
    pub integration_coefficients: Option<&'a CompanionCoefficients>,
    pub time: Value,
    pub dt: Value,
    /// Explicit declarations or solver-owned source/history cause propagation.
    pub phase_events: PhysicalEventOrders<'a>,
}

#[must_use]
pub(in crate::engine::transient) struct PreparedPhysicalEvent {
    state: charge_event::ChargeEventState,
    source_branches: Vec<usize>,
    time: Value,
    dt: Value,
    pub(super) bjt: PreparedBjtHistory,
    pub(super) capacitors: Vec<AcceptedCapacitor>,
    pub(super) windings: Vec<AcceptedWinding>,
    pub(super) diodes: Vec<diodes::AcceptedDiode>,
    pub(super) lines: Vec<lines::PreparedLineEvent>,
    left_limits: Vec<Option<Value>>,
    phase_anchors: Vec<Option<(usize, Value, Value)>>,
    device_impulses: PhysicalDeviceImpulses,
    /// Coefficients of delta and its derivatives for every MNA coordinate.
    descriptor_impulses: Option<Vec<Vec<Value>>>,
}

pub(super) struct AcceptedCapacitor {
    pub(super) voltage: Value,
    pub(super) current: Value,
    // Effective C and absolute product charge, prepared without mutating history.
    expression: Option<(Value, Value)>,
}

pub(super) fn commit_capacitors(circuit: &mut crate::CircuitData, states: &[AcceptedCapacitor]) {
    let caps = &mut circuit.capacitors;
    for (index, state) in states.iter().enumerate() {
        caps.v_prev[index] = state.voltage;
        caps.v_prev_prev[index] = state.voltage;
        caps.v_prev_prev_prev[index] = state.voltage;
        caps.i_prev[index] = state.current;
        if let Some((capacitance, charge)) = state.expression {
            let history = caps.value_expression_states[index]
                .as_mut()
                .expect("validated physical capacitor state");
            history.c_prev = capacitance;
            history.q_prev = charge;
            history.q_prev_prev = charge;
            history.charge_increment_prev = 0.0;
            history.dcdx_prev.clear();
            history.dqdx_prev.clear();
            caps.effective_capacitances[index] = capacitance;
        }
    }
}

pub(super) struct AcceptedWinding {
    pub(super) current: Value,
    pub(super) voltage: Value,
}

fn validate_winding_history(circuit: &crate::CircuitData) -> Result<(), SimulationError> {
    let windings = &circuit.inductors;
    if [
        windings.i_prev.len(),
        windings.i_prev_prev.len(),
        windings.i_prev_prev_prev.len(),
        windings.v_prev.len(),
    ]
    .into_iter()
    .any(|length| length != windings.len())
    {
        return Err(failure("unaligned physical winding history"));
    }
    Ok(())
}

fn prepare_windings(
    circuit: &crate::CircuitData,
    solution: &[Value],
    options: &charge_event::EventOptions,
    abort: &dyn AbortSignal,
) -> Result<Vec<AcceptedWinding>, SimulationError> {
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ResultValues,
        circuit
            .matrix_size()
            .saturating_mul(64)
            .saturating_add(circuit.inductors.len().saturating_mul(2)),
        options.limits.max_result_values,
    )?;
    let mut prepared = Vec::new();
    prepared
        .try_reserve_exact(circuit.inductors.len())
        .map_err(|source| {
            SimulationError::reserve_failed(
                &prepared,
                circuit.inductors.len(),
                "physical event winding history",
                source,
            )
        })?;
    for (index, &ordinal) in circuit.inductors.branch_indices.iter().enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        // The event sampler validated the MNA coordinates and solved state.
        // Finish every potentially unrepresentable voltage before acceptance.
        let voltage = sum([
            (
                Engine::node_voltage(solution, circuit.inductors.node_pos[index]),
                1.0,
            ),
            (
                Engine::node_voltage(solution, circuit.inductors.node_neg[index]),
                -1.0,
            ),
        ]
        .into_iter())?;
        prepared.push(AcceptedWinding {
            current: solution[circuit.num_nodes() + ordinal - 1],
            voltage,
        });
    }
    Ok(prepared)
}

#[allow(clippy::too_many_arguments)]
fn prepare_capacitors(
    circuit: &crate::CircuitData,
    sampler: &PreparedEventCircuit<'_>,
    options: &charge_event::EventOptions,
    step: &PhysicalEventStep<'_>,
    state: &charge_event::ChargeEventState,
    startup: bool,
    device_impulses: &mut PhysicalDeviceImpulses,
    abort: &dyn AbortSignal,
) -> Result<Vec<AcceptedCapacitor>, SimulationError> {
    crate::resource::ResourceLimitError::ensure(
        crate::resource::ResourceKind::ResultValues,
        circuit
            .matrix_size()
            .saturating_mul(64)
            .saturating_add(circuit.capacitors.len().saturating_mul(6)),
        options.limits.max_result_values,
    )?;
    let mut capacitors = Vec::with_capacity(circuit.capacitors.len());
    for (index, stamp) in circuit.capacitors.stamps.iter().enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let p = stamp.pp.row;
        let n = stamp.nn.row;
        let [c, dc_dt] = sampler.capacitor_values(index, step.time, options, abort)?;
        let outgoing_voltage = Engine::differential_voltage(&state.solution, p, n);
        if let PhysicalDeviceImpulses::Jumps { capacitors, .. } = device_impulses {
            let incoming_voltage = if startup {
                circuit.capacitors.v_prev[index]
            } else {
                Engine::differential_voltage(step.incoming, p, n)
            };
            capacitors.push(sum(
                [(c, outgoing_voltage), (-c, incoming_voltage)].into_iter()
            )?);
        }
        capacitors.push(AcceptedCapacitor {
            voltage: outgoing_voltage,
            expression: if circuit.capacitors.value_expressions[index].is_some() {
                Some((c, sum([(c, outgoing_voltage)].into_iter())?))
            } else {
                None
            },
            current: if let Some(ordinal) = circuit.capacitors.ic_branch_indices[index] {
                state.solution[circuit.num_nodes() + ordinal - 1]
            } else {
                sum([
                    (rate(&state.coordinate_rates, p)?, c),
                    (rate(&state.coordinate_rates, n)?, -c),
                    (outgoing_voltage, dc_dt),
                ]
                .into_iter())?
            },
        });
    }
    Ok(capacitors)
}

fn phase_anchors(history: &BjtTransientHistory) -> Vec<Option<(usize, Value, Value)>> {
    history
        .phase
        .iter()
        .map(|phase| {
            phase.as_ref().and_then(|phase| {
                phase
                    .accepted_samples()
                    .next_back()
                    .map(|(time, value)| (phase.accepted_sample_count(), time, value))
            })
        })
        .collect()
}

/// The source events of an event's run, from the first clock it serves, that
/// land with it at a later one (`orders::classify`), each owner's earliest.
fn incoming_source_clocks(
    sources: &PhysicalSourceEvents,
    landing_from: Value,
    time: Value,
) -> Result<Vec<(PhysicalSourceOwner, Value)>, SimulationError> {
    let mut clocks: Vec<(PhysicalSourceOwner, Value)> = Vec::new();
    if landing_from >= time {
        return Ok(clocks);
    }
    let mut clock = landing_from.next_down();
    while let Some(next) = sources.next_after(clock, time)?
        && next < time
    {
        for event in sources.at(next)? {
            if !clocks.iter().any(|(owner, _)| *owner == event.owner) {
                clocks.push((event.owner, next));
            }
        }
        clock = next;
    }
    Ok(clocks)
}

fn failure(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("physical event acceptance: {}", message.into()))
}

fn sum(terms: impl Iterator<Item = (Value, Value)> + Clone) -> Result<Value, SimulationError> {
    let value = rspice_veriloga_runtime::arithmetic::sum_products(terms)
        .map_err(|_| failure("unrepresentable finite device current"))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(failure("nonfinite device current"))
    }
}

fn rate(rates: &[Option<Value>], node: usize) -> Result<Value, SimulationError> {
    if node == 0 {
        return Ok(0.0);
    }
    rates
        .get(node - 1)
        .copied()
        .flatten()
        .filter(|value| value.is_finite())
        .ok_or_else(|| failure("device storage requires an unresolved coordinate rate"))
}

/// The slope of a device's forward current just before an event: from the
/// incoming rates where the event was solved for them, and otherwise the slope
/// an event at the previous point left with. After an ordinary point it is the
/// slope of the interval's chord, which is long enough to resolve one: only an
/// event is followed by a step near the solver's floor.
fn incoming_input_slope(
    model: &crate::device::Bjt,
    step: &PhysicalEventStep<'_>,
    incoming: Option<&charge_event::ChargeEventState>,
    phase: EventPhase<'_>,
    previous: Option<Value>,
) -> Result<Value, SimulationError> {
    if let Some(state) = incoming {
        let internal = model.mna_internal_state_at_solution(step.incoming);
        let input = model
            .legacy_forward_transport_branch(&internal)
            .ok_or_else(|| failure("missing GP input equation"))?;
        let terminals = [
            model.node_collector,
            model.node_base,
            model.node_emitter,
            model.node_substrate,
        ];
        let rates = (0..BJT_INTERNAL_STATE_DIM)
            .map(|node| model.mna_internal_node(node))
            .chain(terminals)
            .map(|node| rate(&state.coordinate_rates, node));
        let slope = input
            .d_internal
            .into_iter()
            .chain(input.d_external)
            .zip(rates)
            .filter(|(derivative, _)| *derivative != 0.0)
            .map(|(derivative, rate)| rate.map(|rate| (derivative, rate)))
            .collect::<Result<Vec<_>, _>>();
        // The incoming equations can leave a rate open.
        if let Ok(terms) = slope {
            return sum(terms.into_iter());
        }
    }
    if let Some(slope) = previous {
        return Ok(slope);
    }
    let (time, value) = phase
        .history
        .accepted_samples()
        .next_back()
        .ok_or_else(|| failure("missing GP history anchor"))?;
    Ok((phase.endpoint - value) / (step.time - time))
}

impl PreparedPhysicalEvent {
    pub(in crate::engine::transient) fn state(&self) -> &charge_event::ChargeEventState {
        &self.state
    }

    /// Integrated current in coulombs, bound to its original MNA coordinate.
    pub(in crate::engine::transient) fn impulses(
        &self,
    ) -> impl ExactSizeIterator<Item = (usize, Value)> + '_ {
        self.source_branches
            .iter()
            .copied()
            .zip(self.state.source_impulses.iter().copied())
    }

    pub(in crate::engine::transient) fn descriptor_impulses(&self) -> Option<&[Vec<Value>]> {
        self.descriptor_impulses.as_deref()
    }

    pub(in crate::engine::transient) fn device_impulses(&self) -> &PhysicalDeviceImpulses {
        &self.device_impulses
    }

    pub(in crate::engine::transient) fn time(&self) -> Value {
        self.time
    }

    pub(in crate::engine::transient) fn phase_context(&self) -> bjt::BjtPhaseContext<'_> {
        bjt::BjtPhaseContext {
            incoming_from: None,
            input_left_limits: Some(&self.left_limits),
        }
    }

    pub(super) fn validate(
        &self,
        circuit: &crate::CircuitData,
        history: &BjtTransientHistory,
        diode_history: &DiodeTransientHistory,
        step: AcceptedReactiveStep<'_>,
        context: bjt::BjtPhaseContext<'_>,
    ) -> Result<(), SimulationError> {
        context.bind(history)?;
        diodes::validate_history(circuit, diode_history)?;
        validate_winding_history(circuit)?;
        if self.dt == 0.0
            || self.time.to_bits() != step.accepted_time.to_bits()
            || self.dt.to_bits() != step.dt.to_bits()
            || self.state.solution.len() != step.accepted_solution.len()
            || !self
                .state
                .solution
                .iter()
                .zip(step.accepted_solution)
                .all(|(a, b)| a.to_bits() == b.to_bits())
            || self.bjt.values.len() != circuit.bjts.len()
            || self.capacitors.len() != circuit.capacitors.len()
            || self.diodes.len() != circuit.diodes.len()
            || self.windings.len() != circuit.inductors.len()
            || self.lines.len() != circuit.tlines.len()
            || context.incoming_from.is_some()
            || context.input_left_limits != Some(self.left_limits.as_slice())
            || self.phase_anchors != phase_anchors(history)
        {
            return Err(failure(
                "prepared event does not match the final solution, time or history context",
            ));
        }
        for (line, prepared) in circuit.tlines.iter().zip(&self.lines) {
            prepared.validate(line)?;
        }
        // Revalidate retained phase ownership at the joint acceptance barrier.
        // An intervening history advance cannot consume a stale preparation.
        for (index, value) in self.bjt.values.iter().enumerate() {
            if let Some(sample) = value.phase_sample {
                let history = history.phase[index]
                    .as_ref()
                    .ok_or_else(|| failure("missing prepared phase history"))?;
                let delay = history
                    .small_signal_delay(self.time, sample.current, sample.delay, None)
                    .map_err(failure)?;
                if delay.to_bits() != sample.delay.to_bits() {
                    return Err(failure("prepared phase delay has changed"));
                }
                sample.validate(history, self.time).map_err(|error| {
                    bjt::phase_acceptance_error(&circuit.bjts.devices[index].name, error)
                })?;
            }
        }
        Ok(())
    }
}

impl Engine {
    /// Start an integration epoch from accepted outgoing storage, retaining
    /// finite charge rates and lead currents for observations and restoration.
    pub(in crate::engine::transient) fn restart_physical_event_history(
        circuit: &mut crate::CircuitData,
        history: &mut BjtTransientHistory,
        diode_history: &mut DiodeTransientHistory,
    ) {
        diode_history.restart_preserving_current(0.0);
        circuit
            .capacitors
            .v_prev_prev
            .clone_from(&circuit.capacitors.v_prev);
        circuit
            .capacitors
            .v_prev_prev_prev
            .clone_from(&circuit.capacitors.v_prev);
        circuit
            .inductors
            .i_prev_prev
            .clone_from(&circuit.inductors.i_prev);
        circuit
            .inductors
            .i_prev_prev_prev
            .clone_from(&circuit.inductors.i_prev);
        for pair in &mut circuit.coupled_inductor_pairs {
            pair.device.restart_current_history();
        }
        history
            .charge_q_prev_prev
            .clone_from(&history.charge_q_prev);
        history
            .charge_q_prev_prev_prev
            .clone_from(&history.charge_q_prev);
        history
            .dynamic_internal_prev_prev
            .clone_from(&history.dynamic_internal_prev);
        history
            .dynamic_linear_prev_prev
            .clone_from(&history.dynamic_linear_prev);
        history.vbe_prev_prev.clone_from(&history.vbe_prev);
        history.vbc_prev_prev.clone_from(&history.vbc_prev);
        history.vcs_prev_prev.clone_from(&history.vcs_prev);
        history.accepted_dt_prev = 0.0;
        history.accepted_dt_prev_prev = 0.0;
    }

    pub(in crate::engine::transient) fn prepare_physical_event(
        &self,
        circuit: &crate::CircuitData,
        history: &BjtTransientHistory,
        step: PhysicalEventStep<'_>,
        options: &charge_event::EventOptions,
        flux_tolerance: Value,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPhysicalEvent, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        validate_winding_history(circuit)?;
        diodes::validate_history(circuit, step.diode_history)?;
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            circuit
                .matrix_size()
                .saturating_mul(64)
                .saturating_add(circuit.diodes.len().saturating_mul(8)),
            options.limits.max_result_values,
        )?;
        let startup = matches!(step.phase_events, PhysicalEventOrders::Startup(_));
        let valid_interval = if startup {
            step.time == 0.0 && step.dt == 0.0
        } else {
            step.dt.is_finite() && step.dt > 0.0
        };
        if !valid_interval || history.phase.len() != circuit.bjts.len() {
            return Err(failure(
                "invalid incoming interval or physical event population",
            ));
        }
        bjt::BjtPhaseContext::default().bind(history)?;
        let mut sampler = PreparedEventCircuit::new(circuit, flux_tolerance, options, abort)?;
        if sampler.linear_descriptor().is_some() {
            return linear::prepare(circuit, history, &step, &sampler, options, abort);
        }
        let mut incoming_from = None;
        if let PhysicalEventOrders::FromCauses {
            sources,
            landing_from,
            ..
        } = &step.phase_events
        {
            incoming_from = Some(*landing_from);
            sampler.set_incoming_source_clocks(incoming_source_clocks(
                sources,
                *landing_from,
                step.time,
            )?);
        }

        let seed = if startup {
            Some(startup::seed(
                circuit,
                history,
                step.diode_history,
                &sampler,
                options,
                abort,
            )?)
        } else {
            None
        };
        let inputs = if let Some(seed) = &seed {
            seed.inputs.clone()
        } else {
            sampler.forward_inputs(step.incoming, abort)?
        };
        let phases: Vec<_> = history
            .phase
            .iter()
            .zip(&inputs)
            .map(|(history, input)| match (history, input) {
                (Some(history), Some(endpoint)) => Ok(Some(EventPhase {
                    history,
                    endpoint: *endpoint,
                    incoming_from,
                })),
                (None, None) => Ok(None),
                _ => Err(failure(
                    "transport history differs from the prepared model population",
                )),
            })
            .collect::<Result<_, _>>()?;
        let topology = sampler.topology(step.time, SourceTimeSide::RightLimit, options, abort)?;
        let classified = orders::classify(circuit, history, &step, &sampler, &topology, abort)?;
        let incoming_q = if let Some(seed) = seed {
            seed.charges
        } else {
            sampler
                .sample(
                    step.time,
                    SourceTimeSide::LeftLimit,
                    step.incoming,
                    &phases,
                    options,
                    abort,
                )?
                .charge_values()
                .to_vec()
        };
        let integrated = if classified.continuous {
            integration::currents(circuit, history, &step, &sampler, &phases, abort)?
        } else {
            None
        };
        // A continuity certificate cannot repair an inaccurate incoming limit
        // by changing its coordinates. Audit the incoming equations first,
        // including ideal-source constraints and finite-rate regularity.
        let incoming_state = if classified.continuous || (!startup && !circuit.tlines.is_empty()) {
            let left = sampler.topology(step.time, SourceTimeSide::LeftLimit, options, abort)?;
            let sample = |solution: &[Value], abort: &dyn AbortSignal| {
                sampler.sample(
                    step.time,
                    SourceTimeSide::LeftLimit,
                    solution,
                    &phases,
                    options,
                    abort,
                )
            };
            Some(if let Some(currents) = &integrated {
                left.solve_integrated(
                    (step.incoming, &incoming_q),
                    currents,
                    options,
                    abort,
                    sample,
                )?
            } else {
                left.solve_continuous(step.incoming, &incoming_q, options, abort, sample)?
            })
        } else {
            None
        };
        let mut chart_trials = 0;
        let state = loop {
            if chart_trials == options.iterations {
                return Err(failure("outgoing GP charge directions did not settle"));
            }
            chart_trials += 1;
            let sample = |solution: &[Value], abort: &dyn AbortSignal| {
                sampler.sample(
                    step.time,
                    SourceTimeSide::RightLimit,
                    solution,
                    &phases,
                    options,
                    abort,
                )
            };
            let state = if matches!(step.phase_events, PhysicalEventOrders::Startup(Some(_))) {
                topology.solve_operating_point(
                    step.incoming,
                    &incoming_q,
                    options,
                    abort,
                    sample,
                )?
            } else if let Some(currents) = &integrated {
                topology.solve_integrated(
                    (step.incoming, &incoming_q),
                    currents,
                    options,
                    abort,
                    sample,
                )?
            } else if classified.continuous {
                topology.solve_continuous(step.incoming, &incoming_q, options, abort, sample)?
            } else {
                topology.solve(step.incoming, &incoming_q, options, abort, sample)?
            };
            // A piecewise charge law needs the chart reached by these actual
            // outgoing rates. Re-solve and audit the coupled system until the
            // chart and its rates agree; never perturb the physical clock or
            // voltage to approximate a one-sided derivative.
            if !sampler.select_outgoing_charge_limits(&state, abort)? {
                break state;
            }
        };
        // Every GP-delayed device must expose its delayed-current port inside
        // the solved event topology.
        for model in sampler.models() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if model.legacy_excess_phase_delay() != 0.0 {
                let (p, n) = model.legacy_forward_transport_nodes().ok_or_else(|| {
                    failure(format!(
                        "BJT '{}' has no prepared GP current port",
                        model.name
                    ))
                })?;
                topology.current_jump_coupling(p, n)?;
            }
        }
        let lines = lines::prepare(
            circuit,
            &step,
            incoming_state.as_ref(),
            &state,
            options,
            abort,
        )?;
        let mut device_impulses = PhysicalDeviceImpulses::prepare(
            classified.continuous,
            circuit.capacitors.len(),
            circuit.bjts.len(),
            circuit.diodes.len(),
        )?;
        let capacitors = prepare_capacitors(
            circuit,
            &sampler,
            options,
            &step,
            &state,
            startup,
            &mut device_impulses,
            abort,
        )?;
        let diodes = diodes::prepare(
            circuit,
            &step,
            &state,
            startup,
            &mut device_impulses,
            options,
            abort,
        )?;
        let windings = prepare_windings(circuit, &state.solution, options, abort)?;
        let budget = self.phase_interpolation_budget();
        let mut values = Vec::with_capacity(circuit.bjts.len());
        let mut left_limits = Vec::with_capacity(circuit.bjts.len());
        for (index, model) in sampler.models().iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let solution = &state.solution;
            let (branches, internal, external) = model
                .mna_charge_state_at_solution_with_forward_limit(
                    solution,
                    sampler.forward_charge_limit(index),
                );
            let internal_rates: Vec<_> = (0..BJT_INTERNAL_STATE_DIM)
                .map(|node| rate(&state.coordinate_rates, model.mna_internal_node(node)))
                .collect::<Result<_, _>>()?;
            let terminals = [
                model.node_collector,
                model.node_base,
                model.node_emitter,
                model.node_substrate,
            ];
            let external_rates: Vec<_> = terminals
                .iter()
                .map(|&node| rate(&state.coordinate_rates, node))
                .collect::<Result<_, _>>()?;
            let mut charges = branches.map(|branch| branch.charge);
            let mut currents = [0.0; BJT_DYNAMIC_CHARGE_COUNT];
            for (current, branch) in currents.iter_mut().zip(&branches) {
                *current = sum(branch
                    .d_internal
                    .iter()
                    .copied()
                    .zip(internal_rates.iter().copied())
                    .chain(
                        branch
                            .d_external
                            .iter()
                            .copied()
                            .zip(external_rates.iter().copied()),
                    ))?;
            }
            if let Some(charge) = model.legacy_external_bc_charge(solution) {
                charges[BJT_QBCX_BRANCH_INDEX] = charge.charge;
                currents[BJT_QBCX_BRANCH_INDEX] = sum([
                    (
                        rate(&state.coordinate_rates, charge.nodes[0])?,
                        charge.capacitance,
                    ),
                    (
                        rate(&state.coordinate_rates, charge.nodes[1])?,
                        -charge.capacitance,
                    ),
                ]
                .into_iter())?;
            }
            if let PhysicalDeviceImpulses::Jumps { bjt_terminals, .. } = &mut device_impulses {
                bjt_terminals.push(impulses::bjt_terminal_charges(
                    model,
                    step.incoming,
                    startup.then_some(&history.charge_q_prev[index]),
                    &charges,
                    &branches
                        .each_ref()
                        .map(|branch| (branch.pos_external, branch.neg_external)),
                )?);
            }
            let mut terminal = model.mna_terminal_currents_at_solution(solution);
            if let Some(phase) = phases[index] {
                let correction = bjt::BjtPhaseTrial {
                    history: (phase.history).into(),
                    time: step.time,
                    left_limit: Some(phase.endpoint),
                    incoming_from: None,
                }
                .correction(model, &internal)
                .map_err(failure)?;
                if let Some(i) = correction.pos_external {
                    terminal[i] += correction.current;
                }
                if let Some(i) = correction.neg_external {
                    terminal[i] -= correction.current;
                }
            }
            for (branch, current) in branches.iter().zip(currents) {
                if let Some(i) = branch.pos_external {
                    terminal[i] += current;
                }
                if let Some(i) = branch.neg_external {
                    terminal[i] -= current;
                }
            }
            let selected = classified.orders[index];
            let phase_sample = if let Some(phase) = phases[index] {
                let input = model
                    .legacy_forward_transport_branch(&internal)
                    .ok_or_else(|| failure("missing GP input equation"))?;
                let outgoing_slope = sum(input
                    .d_internal
                    .iter()
                    .copied()
                    .zip(internal_rates.iter().copied())
                    .chain(
                        input
                            .d_external
                            .iter()
                            .copied()
                            .zip(external_rates.iter().copied()),
                    ))?;
                let forward = input.current;
                if selected.is_none() && forward != phase.endpoint {
                    return Err(failure(format!(
                        "BJT '{}' changed input without a physical event record",
                        model.name
                    )));
                }
                let input_limit =
                    crate::device::Bjt::legacy_forward_transport_input(&input, &internal);
                let launches = |order| -> Result<bool, SimulationError> {
                    let Some(passage) = classified.passage else {
                        return Ok(true);
                    };
                    let incoming_slope = incoming_input_slope(
                        model,
                        &step,
                        incoming_state.as_ref(),
                        phase,
                        history.phase_outgoing_slopes[index],
                    )?;
                    Ok(passage.launches(
                        order,
                        forward.abs().max(phase.endpoint.abs()),
                        forward - phase.endpoint,
                        outgoing_slope - incoming_slope,
                        budget.tolerance(input_limit),
                    ))
                };
                let event = match selected {
                    Some(order) if launches(order)? => Some(AcceptedBjtPhaseEvent {
                        left_limit: phase.endpoint,
                        order,
                    }),
                    _ => None,
                };
                let delay = model.legacy_excess_phase_delay();
                let sample = AcceptedBjtPhaseSample {
                    outgoing_slope: Some(outgoing_slope),
                    current: forward,
                    delay,
                    event,
                    input: input_limit,
                };
                if startup {
                    sample
                        .validate(&DelayBuffer::new(0), 0.0)
                        .map_err(|error| bjt::phase_acceptance_error(&model.name, error))?;
                } else {
                    sample
                        .validate(phase.history, step.time)
                        .map_err(|error| bjt::phase_acceptance_error(&model.name, error))?;
                }
                left_limits.push(event.map(|event| event.left_limit));
                Some(sample)
            } else {
                if selected.is_some() {
                    return Err(failure(
                        "physical phase event attached to a model without delay",
                    ));
                }
                left_limits.push(None);
                None
            };
            let linear = (!circuit.bjts.devices[index].mna_promoted())
                .then(|| Self::bjt_predictor_linear_branch_state(model, external, internal));
            let voltages = model.mna_junction_voltages(solution);
            if !charges
                .iter()
                .chain(&currents)
                .chain(&internal)
                .chain(&voltages)
                .chain(&terminal)
                .all(|value| value.is_finite())
            {
                return Err(failure(format!(
                    "BJT '{}' has nonfinite physical event history",
                    model.name
                )));
            }
            values.push(AcceptedBjtValues {
                excess_phase: None,
                phase_sample,
                charges,
                currents,
                internal,
                linear,
                voltages,
                lead_currents: Some(terminal),
            });
        }
        let bjt = PreparedBjtHistory {
            values,
            dt: step.dt,
            accepted_time: step.time,
        };
        if !startup
            && let Some(control) =
                bjt.phase_step_control(circuit, history, self.phase_interpolation_budget())?
        {
            control.ensure_acceptable(circuit)?;
        }
        Ok(PreparedPhysicalEvent {
            state,
            source_branches: topology.source_branches().collect(),
            time: step.time,
            dt: step.dt,
            bjt,
            capacitors,
            diodes,
            windings,
            lines,
            left_limits,
            phase_anchors: phase_anchors(history),
            device_impulses,
            descriptor_impulses: None,
        })
    }
}

#[cfg(test)]
static EMPTY_DIODES: DiodeTransientHistory = DiodeTransientHistory {
    vd_prev: Vec::new(),
    vd_prev_prev: Vec::new(),
    qd_prev: Vec::new(),
    qd_prev_prev: Vec::new(),
    qd_prev_prev_prev: Vec::new(),
    cqd_prev: Vec::new(),
    accepted_dt_prev: 0.0,
    accepted_dt_prev_prev: 0.0,
};

#[cfg(test)]
mod tests;
