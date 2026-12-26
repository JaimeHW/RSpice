//! DC/IC storage to outgoing transient state at exactly time zero.
//! Preparation reads the selected device histories, not the waveform's
//! nominal incoming side. All fallible work precedes publication.

use super::*;
use crate::engine::convergence::{
    AcceptedTransientOperatingPointContract, TransientOperatingPointLinearSystem,
};

#[cfg(test)]
mod contract_tests;

impl Engine {
    /// Whether the outgoing equations start from an unconstrained operating
    /// point. This checks source-side and conditioning identity; the event
    /// solve independently audits charge, algebraic constraints and
    /// finite-current KCL.
    fn starts_from_operating_point(
        &self,
        circuit: &crate::CircuitData,
        contract: Option<AcceptedTransientOperatingPointContract>,
        options: &charge_event::EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<bool, SimulationError> {
        let Some(contract) = contract else {
            return Ok(false);
        };
        if contract.linear_system != TransientOperatingPointLinearSystem::IdealInductorShorts
            // A line owns incoming waves as well as electrical coordinates;
            // an OP certificate alone does not authenticate that history.
            || !circuit.tlines.is_empty()
            // An IC capacitor's voltage constraint is released into a
            // dynamic current equation. Its bias is not a static balance.
            || circuit.capacitors.ic_branch_indices.iter().any(Option::is_some)
            || !circuit.behavioral_sources.has_smooth_physical_equations()
            || contract.nodal_gmin != options.nodal_gmin
            || contract.junction_gmin.is_some_and(|gmin| {
                gmin != self.effective_device_junction_gmin(self.config.convergence_config.gmin_target)
            })
        {
            return Ok(false);
        }
        let voltage = &circuit.voltage_sources;
        let current = &circuit.current_sources;
        // Compare the authored forcing itself, not its residual after it is
        // summed with other contributions: a tiny source jump remains real.
        for i in 0..voltage.len().max(current.len()) {
            if i.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if (i < voltage.len()
                && voltage.transient_value_at_on_side(i, 0.0, SourceTimeSide::Published)
                    != voltage.transient_value_at_on_side(i, 0.0, SourceTimeSide::RightLimit))
                || (i < current.len()
                    && current.value_at_time_on_side(i, 0.0, SourceTimeSide::Published)
                        != current.value_at_time_on_side(i, 0.0, SourceTimeSide::RightLimit))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn aligned(count: usize, lengths: &[usize]) -> Result<(), SimulationError> {
    if lengths.iter().any(|length| *length != count) {
        Err(failure("unaligned physical startup history"))
    } else {
        Ok(())
    }
}

/// The same authored C/L/mutual products feed finite and distributional
/// startup owners. Rows use the circuit's one-based, ground-aware convention.
pub(super) fn linear_storage_terms<'a>(
    circuit: &'a crate::CircuitData,
    currents: &'a [Value],
) -> impl Iterator<Item = (usize, Value, Value)> + 'a {
    let c = &circuit.capacitors;
    let l = &circuit.inductors;
    let nodes = circuit.num_nodes();
    let caps = c.stamps.iter().enumerate().flat_map(move |(i, stamp)| {
        if c.value_expressions[i].is_some() {
            [(0, 0.0, 0.0); 2]
        } else if let Some(ordinal) = c.ic_branch_indices[i] {
            [
                (nodes + ordinal, -c.capacitances[i], c.v_prev[i]),
                (0, 0.0, 0.0),
            ]
        } else {
            [
                (stamp.pp.row, c.capacitances[i], c.v_prev[i]),
                (stamp.nn.row, -c.capacitances[i], c.v_prev[i]),
            ]
        }
    });
    let windings = l
        .branch_indices
        .iter()
        .enumerate()
        .map(move |(i, &ordinal)| (nodes + ordinal, -l.inductances[i], l.i_prev[i]));
    let mutual = circuit.coupled_inductor_pairs.iter().flat_map(move |pair| {
        let a = nodes + pair.branch1_ordinal;
        let b = nodes + pair.branch2_ordinal;
        [
            (a, -pair.device.m, currents[b - 1]),
            (b, -pair.device.m, currents[a - 1]),
        ]
    });
    caps.chain(windings)
        .chain(mutual)
        .filter(|&(row, _, _)| row != 0)
}

pub(super) fn startup_winding_currents(
    circuit: &crate::CircuitData,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let c = &circuit.capacitors;
    let l = &circuit.inductors;
    aligned(
        c.len(),
        &[
            c.v_prev.len(),
            c.v_prev_prev.len(),
            c.v_prev_prev_prev.len(),
            c.i_prev.len(),
        ],
    )?;
    aligned(
        l.len(),
        &[
            l.i_prev.len(),
            l.i_prev_prev.len(),
            l.i_prev_prev_prev.len(),
            l.v_prev.len(),
        ],
    )?;
    let mut currents = Vec::new();
    currents
        .try_reserve_exact(circuit.matrix_size())
        .map_err(|source| {
            SimulationError::reserve_failed(
                &currents,
                circuit.matrix_size(),
                "initial winding current coordinates",
                source,
            )
        })?;
    currents.resize(circuit.matrix_size(), 0.0);
    for (index, &ordinal) in l.branch_indices.iter().enumerate() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        currents[circuit.num_nodes() + ordinal - 1] = l.i_prev[index];
    }
    Ok(currents)
}

/// The incoming charges and fluxes of the selected DC/IC history.
pub(super) fn seed(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    diode_history: &DiodeTransientHistory,
    sampler: &PreparedEventCircuit<'_>,
    options: &charge_event::EventOptions,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, SimulationError> {
    aligned(
        circuit.bjts.len(),
        &[
            history.excess_phase.len(),
            history.vbe_prev.len(),
            history.vbe_prev_prev.len(),
            history.ibe_prev.len(),
            history.vbc_prev.len(),
            history.vbc_prev_prev.len(),
            history.ibc_prev.len(),
            history.vcs_prev.len(),
            history.vcs_prev_prev.len(),
            history.ics_prev.len(),
            history.charge_q_prev.len(),
            history.charge_q_prev_prev.len(),
            history.charge_q_prev_prev_prev.len(),
            history.charge_cq_prev.len(),
            history.accepted_external_bc_current.len(),
            history.accepted_terminal_currents.len(),
            history.dynamic_internal_prev.len(),
            history.dynamic_internal_prev_prev.len(),
            history.dynamic_linear_prev.len(),
            history.dynamic_linear_prev_prev.len(),
        ],
    )?;
    let currents = startup_winding_currents(circuit, abort)?;
    let mut charges = vec![0.0; circuit.matrix_size()];
    let mut add = |row: usize, value: Value| -> Result<(), SimulationError> {
        if !value.is_finite() {
            return Err(failure("nonfinite initial charge or flux"));
        }
        if row != 0 {
            charges[row - 1] = sum([(charges[row - 1], 1.0), (value, 1.0)].into_iter())?;
        }
        Ok(())
    };
    for (row, coefficient, coordinate) in linear_storage_terms(circuit, &currents) {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        add(row, sum([(coefficient, coordinate)].into_iter())?)?;
    }
    for (index, expression) in circuit.capacitors.value_expressions.iter().enumerate() {
        if expression.is_some() {
            let [capacitance, _] = sampler.capacitor_values(index, 0.0, options, abort)?;
            let charge = sum([(capacitance, circuit.capacitors.v_prev[index])].into_iter())?;
            if let Some(ordinal) = circuit.capacitors.ic_branch_indices[index] {
                add(circuit.num_nodes() + ordinal, -charge)?;
            } else {
                let stamp = circuit.capacitors.stamps[index];
                add(stamp.pp.row, charge)?;
                add(stamp.nn.row, -charge)?;
            }
        }
    }
    diodes::validate_history(circuit, diode_history)?;
    for (diode, &charge) in circuit.diodes.devices.iter().zip(&diode_history.qd_prev) {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        add(diode.node_anode, charge)?;
        add(diode.node_cathode, -charge)?;
    }
    for (index, model) in sampler.models().iter().enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if history.dynamic_internal_prev[index]
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(failure("nonfinite initial BJT coordinates"));
        }
        // These are the same per-branch incidences used to prepare the jump
        // topology, including an externalized XCJC base/collector charge.
        for (branch, (port, &charge)) in model
            .charge_storage_nodes()
            .iter()
            .zip(&history.charge_q_prev[index])
            .enumerate()
        {
            if !charge.is_finite() {
                return Err(failure("nonfinite initial BJT charge"));
            }
            if let Some((positive, negative)) = port {
                let charge = model.charge_branch_polarity(branch) * charge;
                add(*positive, charge)?;
                add(*negative, -charge)?;
            }
        }
        // The history may have been seeded for another PTF or TF.
        let delay = history.excess_phase[index].map_or(0.0, |network| network.delay);
        if delay != model.legacy_excess_phase_delay() {
            return Err(failure("startup excess phase belongs to another model"));
        }
    }
    Ok(charges)
}

/// Finite outgoing rates and integrated source currents remain separate
/// observables. Neither represents an elapsed integration interval. Only
/// tests read the rates, to check the startup event operator.
pub(in crate::engine::transient) struct PhysicalStartupReport {
    #[cfg(test)]
    pub coordinate_rates: Vec<Option<Value>>,
    pub impulses: Vec<(usize, Value)>,
}

/// Exclusive model and history targets promoted together at startup.
pub(in crate::engine::transient) struct PhysicalStartupTargets<'a> {
    pub circuit: &'a mut crate::CircuitData,
    pub solution: &'a mut Vec<Value>,
    pub history: &'a mut BjtTransientHistory,
    pub diode_history: &'a mut DiodeTransientHistory,
    pub operating_point: Option<AcceptedTransientOperatingPointContract>,
}

impl Engine {
    /// Consume the already selected DC/IC histories and publish one physical
    /// outgoing point. Exclusive targets cannot change between preparation
    /// and commit; cancellation or any failure leaves all targets untouched.
    #[cfg(test)]
    pub(in crate::engine::transient) fn transition_physical_startup(
        &self,
        circuit: &mut crate::CircuitData,
        solution: &mut Vec<Value>,
        history: &mut BjtTransientHistory,
        options: &charge_event::EventOptions,
        flux_tolerance: Value,
        abort: &dyn AbortSignal,
    ) -> Result<PhysicalStartupReport, SimulationError> {
        self.transition_physical_startup_with_observation(
            PhysicalStartupTargets {
                circuit,
                solution,
                history,
                diode_history: &mut DiodeTransientHistory::default(),
                operating_point: None,
            },
            options,
            flux_tolerance,
            abort,
            |_| Ok(()),
        )
        .map(|(report, ())| report)
    }

    /// Prepare observations while state is private, then cross the physical
    /// commit barrier. A refused observation leaves every model target intact.
    pub(in crate::engine::transient) fn transition_physical_startup_with_observation<T>(
        &self,
        targets: PhysicalStartupTargets<'_>,
        options: &charge_event::EventOptions,
        flux_tolerance: Value,
        abort: &dyn AbortSignal,
        prepare_observation: impl FnOnce(&PreparedPhysicalEvent) -> Result<T, SimulationError>,
    ) -> Result<(PhysicalStartupReport, T), SimulationError> {
        let PhysicalStartupTargets {
            circuit,
            solution,
            history,
            diode_history,
            operating_point,
        } = targets;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            circuit
                .matrix_size()
                .saturating_mul(64)
                .saturating_add(circuit.bjts.len().saturating_mul(512)),
            options.limits.max_result_values,
        )?;
        let point = self.prepare_physical_event(
            circuit,
            history,
            PhysicalEventStep {
                diode_history,
                integration_coefficients: None,
                incoming: solution,
                time: 0.0,
                dt: 0.0,
                causes: PhysicalEventCauses::Startup {
                    from_operating_point: self.starts_from_operating_point(
                        circuit,
                        operating_point,
                        options,
                        abort,
                    )?,
                },
            },
            options,
            flux_tolerance,
            abort,
        )?;
        let impulses: Vec<_> = point.impulses().collect();
        let observation = prepare_observation(&point)?;
        let mut outgoing = history.try_clone()?;
        Self::commit_bjt_history(&mut outgoing, point.bjt);
        outgoing
            .charge_q_prev_prev
            .clone_from(&outgoing.charge_q_prev);
        outgoing
            .charge_q_prev_prev_prev
            .clone_from(&outgoing.charge_q_prev);
        outgoing
            .dynamic_internal_prev_prev
            .clone_from(&outgoing.dynamic_internal_prev);
        outgoing
            .dynamic_linear_prev_prev
            .clone_from(&outgoing.dynamic_linear_prev);
        outgoing.vbe_prev_prev.clone_from(&outgoing.vbe_prev);
        outgoing.vbc_prev_prev.clone_from(&outgoing.vbc_prev);
        outgoing.vcs_prev_prev.clone_from(&outgoing.vcs_prev);
        outgoing.accepted_dt_prev = 0.0;
        outgoing.accepted_dt_prev_prev = 0.0;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        // No fallible work remains. Preserve finite dQ/dt and terminal
        // currents; an ordinary integration-history reset would erase them.
        for (line, prepared) in circuit.tlines.iter_mut().zip(point.lines) {
            line.commit_history_event(prepared.sample);
        }
        commit_capacitors(circuit, &point.capacitors);
        for (index, winding) in point.windings.into_iter().enumerate() {
            circuit.inductors.i_prev[index] = winding.current;
            circuit.inductors.i_prev_prev[index] = winding.current;
            circuit.inductors.i_prev_prev_prev[index] = winding.current;
            circuit.inductors.v_prev[index] = winding.voltage;
        }
        diodes::commit(diode_history, &point.diodes);
        diode_history.restart_preserving_current(0.0);
        // The outgoing junction bias is already solved, even under UIC.
        // Starting Newton at Vcrit instead can lose the finite current to
        // rounding against a much larger first-step diffusion charge.
        for (diode, &voltage) in circuit
            .diodes
            .devices
            .iter_mut()
            .zip(&diode_history.vd_prev)
        {
            diode.seed_accepted_periodic_bias(voltage);
        }
        circuit.reset_coupled_inductor_pair_state(&point.state.solution);
        *history = outgoing;
        *solution = point.state.solution;
        Ok((
            PhysicalStartupReport {
                #[cfg(test)]
                coordinate_rates: point.state.coordinate_rates,
                impulses,
            },
            observation,
        ))
    }
}
