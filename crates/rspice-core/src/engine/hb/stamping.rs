use super::*;
// Only the unit tests below construct these records directly; the
// production paths in this module receive them already built.
use crate::analysis::harmonic_balance::{HbSwitchNodes, HbVoltageSwitchModel};
#[cfg(test)]
use crate::device::passive::CoupledWinding;

#[derive(Debug, Clone, Copy)]
enum PeriodicMnaRegistration {
    Capacitor(usize),
    VoltageSource(usize),
    Inductor(usize),
    TransformerWinding(usize, usize),
    TlinePort(usize, usize),
    CplPort(usize, bool, usize),
    /// An N-port's port, by N-port and port.
    NPortPort(usize, usize),
    Resistor(usize),
    Vcvs(usize),
    Ccvs(usize),
    BjtBase(usize),
    BehavioralVoltage(usize),
    /// A generated compact model's own branch.
    #[cfg(feature = "veriloga-builtins-base")]
    GeneratedVerilogA,
}

pub(super) enum BehavioralBasis<'a> {
    Periodic {
        autonomous: bool,
        retained: bool,
        abort: &'a dyn AbortSignal,
    },
    QuasiPeriodic(&'a crate::analysis::quasi_periodic::QuasiPeriodicGrid),
}

impl Engine {
    pub(in crate::engine::hb) fn hb_stamp_supported_nonlinear_devices(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        num_nodes: usize,
        basis: BehavioralBasis<'_>,
    ) -> Result<(), SimulationError> {
        use crate::analysis::harmonic_balance::{DepletionCap, NonlinearDeviceInstance};

        let (autonomous, quasi_periodic, retained) = match &basis {
            BehavioralBasis::Periodic {
                autonomous,
                retained,
                ..
            } => (*autonomous, false, *retained),
            BehavioralBasis::QuasiPeriodic(_) => (false, true, false),
        };
        // A generated model is sampled for the lattice of a quasi-periodic
        // solve, whose registry's own fundamental is a placeholder no line
        // of the lattice has.
        #[cfg(feature = "veriloga-builtins-base")]
        let generated_lattice_hz = match &basis {
            BehavioralBasis::Periodic { .. } => None,
            BehavioralBasis::QuasiPeriodic(grid) => Some(grid.highest_frequency_hz()),
        };
        solver
            .set_periodic_capacitors(&circuit.capacitors, autonomous, quasi_periodic, retained)
            .map_err(super::hb_kernel_error)?;
        match basis {
            BehavioralBasis::Periodic {
                autonomous,
                retained,
                abort,
            } => solver.set_periodic_behavioral_sources(
                &circuit.behavioral_sources,
                autonomous,
                self.config.resource_limits.max_result_values,
                retained,
                abort,
            ),
            BehavioralBasis::QuasiPeriodic(grid) => {
                solver.set_quasi_periodic_behavioral_sources(&circuit.behavioral_sources, grid)
            }
        }
        .map_err(super::hb_kernel_error)?;
        // The lift rewrites the expressions that read the phases; they are
        // compiled before the solve evaluates them.
        #[cfg(behavioral_kernels)]
        if quasi_periodic {
            let (sources, capacitors) = solver.behavioral_expressions_mut();
            self.install_expression_kernels(sources, capacitors, [])?;
        }

        for bjt in &circuit.bjts.devices {
            solver
                .add_native_bjt(bjt.clone())
                .map_err(super::hb_kernel_error)?;
        }

        for device in &circuit.bsim3v3.devices {
            solver
                .add_native_bsim3(device.clone())
                .map_err(super::hb_kernel_error)?;
        }

        for device in &circuit.bsim4v8.devices {
            solver
                .add_native_bsim4(device.clone())
                .map_err(super::hb_kernel_error)?;
        }

        for diode in &circuit.diodes.devices {
            let anode = Self::hb_node_to_solver_index(diode.node_anode, num_nodes);
            let cathode = Self::hb_node_to_solver_index(diode.node_cathode, num_nodes);
            solver.add_named_resolved_diode(
                diode.name.clone(),
                NonlinearDeviceInstance::diode(anode, cathode, diode.is, diode.n)
                    .with_thermal_voltage(diode.vt)
                    .with_junction_caps(
                        DepletionCap::new(
                            diode.cj0,
                            diode.vj,
                            diode.bottom_grading_coefficient(),
                            diode.bottom_depletion_coefficient(),
                        ),
                        DepletionCap::none(),
                        diode.tt,
                    ),
                diode.resolved_level_one_junction(),
                diode.is_noiseless()
                    || diode
                        .split_sidewall_owner()
                        .is_some_and(|owner| circuit.device_is_noiseless(owner)),
            );
        }

        for mos in &circuit.mosfets.devices {
            solver
                .add_native_mos(mos.clone())
                .map_err(super::hb_kernel_error)?;
        }

        for vdmos in &circuit.vdmoses.devices {
            solver
                .add_native_vdmos(vdmos.clone())
                .map_err(super::hb_kernel_error)?;
        }

        // The capability gate admits only memoryless code models the
        // collocation sampler reads through node voltages.
        for instance in &circuit.xspice_instances {
            if crate::engine::analysis_capability::mixed_instant_dac(circuit, instance) {
                continue;
            }
            solver
                .add_code_model(crate::xspice::XspiceInstance::clone(instance))
                .map_err(super::hb_kernel_error)?;
        }

        for jfet in &circuit.jfets {
            let drain = Self::hb_node_to_solver_index(jfet.drain, num_nodes);
            let gate = Self::hb_node_to_solver_index(jfet.gate, num_nodes);
            let source = Self::hb_node_to_solver_index(jfet.source, num_nodes);
            let beta = jfet.params.beta;
            let instance = match jfet.jfet_type {
                crate::device::JfetType::NJF => NonlinearDeviceInstance::njfet(
                    drain,
                    gate,
                    source,
                    jfet.params.vto,
                    beta,
                    jfet.params.lambda,
                    jfet.params.is,
                ),
                crate::device::JfetType::PJF => NonlinearDeviceInstance::pjfet(
                    drain,
                    gate,
                    source,
                    jfet.params.vto,
                    beta,
                    jfet.params.lambda,
                    jfet.params.is,
                ),
            };
            let constants = jfet.physical_constants();
            let vt_jfet = constants.boltzmann * jfet.resolved_instance_temperature()
                / constants.electron_charge;
            let instance = instance
                .with_thermal_voltage(vt_jfet)
                .with_junction_gmin(jfet.stamped_junction_gmin())
                .with_jfet_acting_source_gmin(jfet.stamped_acting_source_gmin())
                .with_junction_caps(
                    DepletionCap::new(jfet.params.cgs, jfet.params.pb, jfet.params.m, 0.5),
                    DepletionCap::new(jfet.params.cgd, jfet.params.pb, jfet.params.m, 0.5),
                    0.0,
                );
            if let Some(temp_k) = jfet.noise_absolute_temperature() {
                solver.add_named_nonlinear_device_with_absolute_noise_temperature(
                    jfet.name.clone(),
                    instance,
                    temp_k,
                );
            } else {
                solver.add_named_nonlinear_device_with_noise_temperature_offset(
                    jfet.name.clone(),
                    instance,
                    jfet.noise_dtemp,
                );
            }
        }

        for sw in &circuit.vswitches {
            let node_pos = Self::hb_node_to_solver_index(sw.node_pos, num_nodes);
            let node_neg = Self::hb_node_to_solver_index(sw.node_neg, num_nodes);
            let ctrl_pos = Self::hb_node_to_solver_index(sw.ctrl_pos, num_nodes);
            let ctrl_neg = Self::hb_node_to_solver_index(sw.ctrl_neg, num_nodes);
            solver.add_named_voltage_switch(
                sw.name.clone(),
                NonlinearDeviceInstance::voltage_switch(
                    HbSwitchNodes {
                        node_pos,
                        node_neg,
                        ctrl_pos,
                        ctrl_neg,
                    },
                    HbVoltageSwitchModel {
                        vt: sw.vt,
                        vh: if sw.uses_arctan_control() { 0.0 } else { sw.vh },
                        ron: sw.ron,
                        roff: sw.roff,
                        smooth: sw.smooth,
                    },
                ),
                sw.resolved_branch(),
            );
        }

        if !circuit.noiseless_devices.is_empty() {
            solver.disable_nonlinear_noise_where(|name| circuit.device_is_noiseless(name));
        }

        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices().iter() {
            solver
                .try_add_veriloga_device(device.clone())
                .map_err(super::hb_kernel_error)?;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            solver
                .try_add_generated_veriloga_device(
                    device.clone(),
                    circuit.generated_simulation_parameters,
                    generated_lattice_hz,
                )
                .map_err(super::hb_kernel_error)?;
        }
        Ok(())
    }

    /// Stamp resistors into HB solver G matrix
    pub(in crate::engine::hb) fn hb_stamp_resistors(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
    ) {
        for i in 0..circuit.resistors.len() {
            let np = circuit.resistors.stamps[i].pp.row;
            let nn = circuit.resistors.stamps[i].nn.row;
            let g = circuit.resistors.conductances[i];
            let small_signal_g = circuit.resistors.small_signal_conductance(i);

            self.hb_stamp_conductance_pair(solver, np, nn, g, small_signal_g);
        }
        if circuit.global_shunt_conductance != 0.0 {
            // GSHUNT loads the orbit. Only the physical RSHUNT remains
            // in the perturbation equations, as in the ordinary AC stamp.
            let small_signal_shunt =
                circuit.global_shunt_conductance - circuit.large_signal_shunt_conductance;
            for node in 1..=circuit.num_nodes() {
                if circuit.has_global_shunt_at(node - 1) {
                    self.hb_stamp_conductance_pair(
                        solver,
                        node,
                        0,
                        circuit.global_shunt_conductance,
                        small_signal_shunt,
                    );
                }
            }
        }
        for tie in circuit.part_ties() {
            self.hb_stamp_conductance_pair(
                solver,
                tie.node,
                0,
                Self::HB_PART_TIE_CONDUCTANCE,
                Self::HB_PART_TIE_CONDUCTANCE,
            );
        }
    }

    /// What holds an isolated part's tied node here, where a branch of its own
    /// would show up as a current of the result. The part's currents sum to
    /// zero, so none is left to flow in it and the node stands at the tie's
    /// level whatever this conductance is. One siemens is far above the
    /// rounding of that sum: no time step divides a capacitance here, and
    /// `2*pi*f*C` stays within a few decades of it.
    const HB_PART_TIE_CONDUCTANCE: Value = 1.0;

    fn hb_stamp_conductance_pair(
        &self,
        solver: &mut HbSolver,
        np: usize,
        nn: usize,
        conductance: Value,
        small_signal_conductance: Value,
    ) {
        if np == nn {
            return;
        }
        let mut stamp = |row: usize, column: usize, sign: Value| {
            solver.add_conductance_with_small_signal(
                row,
                column,
                sign * conductance,
                sign * small_signal_conductance,
            );
        };
        if np > 0 && nn > 0 {
            let i = np - 1;
            let j = nn - 1;
            stamp(i, i, 1.0);
            stamp(i, j, -1.0);
            stamp(j, i, -1.0);
            stamp(j, j, 1.0);
        } else if np > 0 {
            stamp(np - 1, np - 1, 1.0);
        } else if nn > 0 {
            stamp(nn - 1, nn - 1, 1.0);
        }
    }

    /// Stamp capacitors into HB solver C matrix
    pub(in crate::engine::hb) fn hb_stamp_capacitors(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
    ) {
        for i in 0..circuit.capacitors.len() {
            if circuit.capacitors.value_expressions[i].is_some()
                || circuit.capacitors.ic_branch_indices[i].is_some()
            {
                continue;
            }
            let np = circuit.capacitors.stamps[i].pp.row;
            let nn = circuit.capacitors.stamps[i].nn.row;
            let c = circuit.capacitors.capacitances[i];

            // Stamp capacitance matrix
            self.hb_stamp_admittance(solver, np, nn, c, false);
        }
    }

    /// Register every supported exact HB MNA branch in the circuit's
    /// canonical one-based branch order.
    ///
    /// Linear HB, PAC, and PNoise support independent and controlled
    /// voltage-source, coupled/uncoupled-inductor, transformer-winding, and
    /// branch-form resistor equations. If authored
    /// voltage-source spectra were registered first, the exact descriptors
    /// retain them for the large-signal solve; otherwise they describe
    /// zero-valued small-signal constraints. The caller rejects other branch
    /// families before this boundary, and this routine independently proves a
    /// complete unique map.
    pub(in crate::engine::hb) fn hb_stamp_periodic_mna_branches(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
    ) -> Result<(), SimulationError> {
        circuit.resistors.validate_ac_overrides()?;
        let branch_count = circuit.num_branches();
        let mut registrations = Vec::new();
        registrations
            .try_reserve_exact(branch_count)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "periodic MNA canonical branch-map allocation failed: {error}"
                ))
            })?;
        registrations.resize(branch_count, None);
        let canonical_branch_names = circuit.branch_names_sorted();
        if canonical_branch_names.len() != branch_count {
            return Err(SimulationError::Circuit(format!(
                "periodic MNA canonical branch-name registry has {} entries for {branch_count} branches",
                canonical_branch_names.len()
            )));
        }
        let mut tline_branches = vec![None; circuit.tlines.len()];
        let mut cpl_branches = vec![None; circuit.coupled_tlines.len()];

        for (index, ordinal) in circuit.capacitors.ic_branch_indices.iter().enumerate() {
            let Some(ordinal) = ordinal else {
                continue;
            };
            let name = &circuit.capacitors.names[index];
            let slot = ordinal
                .checked_sub(1)
                .and_then(|index| registrations.get_mut(index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "capacitor '{name}' has an invalid periodic branch ordinal"
                    ))
                })?;
            if slot
                .replace(PeriodicMnaRegistration::Capacitor(index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "capacitor '{name}' duplicates a periodic branch"
                )));
            }
        }

        for (index, source) in circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .enumerate()
        {
            let slot = source
                .branch_ordinal
                .checked_sub(1)
                .and_then(|index| registrations.get_mut(index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "behavioral source '{}' has an invalid periodic branch ordinal",
                        source.name
                    ))
                })?;
            if slot
                .replace(PeriodicMnaRegistration::BehavioralVoltage(index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "behavioral source '{}' duplicates a periodic branch",
                    source.name
                )));
            }
        }

        for source_index in 0..circuit.voltage_sources.len() {
            if circuit.is_part_tie(source_index) {
                continue;
            }
            let name = circuit
                .voltage_sources
                .names
                .get(source_index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA voltage-source storage is missing name row {source_index}"
                    ))
                })?;
            circuit
                .voltage_sources
                .node_pos
                .get(source_index)
                .zip(circuit.voltage_sources.node_neg.get(source_index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA voltage source '{name}' has incomplete terminal storage"
                    ))
                })?;
            let branch_ordinal = *circuit
                .voltage_sources
                .branch_indices
                .get(source_index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA voltage source '{name}' is missing its canonical branch ordinal"
                    ))
                })?;
            let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA voltage source '{name}' has invalid branch ordinal 0"
                ))
            })?;
            let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA voltage source '{name}' has branch ordinal {branch_ordinal}, outside 1..={branch_count}"
                ))
            })?;
            if slot
                .replace(PeriodicMnaRegistration::VoltageSource(source_index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA branch ordinal {branch_ordinal} is assigned more than once"
                )));
            }
        }

        for inductor_index in 0..circuit.inductors.len() {
            let name = circuit.inductors.names.get(inductor_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA inductor storage is missing name row {inductor_index}"
                ))
            })?;
            circuit
                .inductors
                .node_pos
                .get(inductor_index)
                .zip(circuit.inductors.node_neg.get(inductor_index))
                .zip(circuit.inductors.inductances.get(inductor_index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA inductor '{name}' has incomplete terminal/value storage"
                    ))
                })?;
            let branch_ordinal = *circuit
                .inductors
                .branch_indices
                .get(inductor_index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA inductor '{name}' is missing its canonical branch ordinal"
                    ))
                })?;
            let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA inductor '{name}' has invalid branch ordinal 0"
                ))
            })?;
            let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA inductor '{name}' has branch ordinal {branch_ordinal}, outside 1..={branch_count}"
                ))
            })?;
            if slot
                .replace(PeriodicMnaRegistration::Inductor(inductor_index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA branch ordinal {branch_ordinal} is assigned more than once"
                )));
            }
        }

        for resistor_index in 0..circuit.resistor_branches.len() {
            let name = circuit
                .resistor_branches
                .names
                .get(resistor_index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA branch-form resistor storage is missing name row {resistor_index}"
                    ))
                })?;
            circuit
                .resistor_branches
                .node_pos
                .get(resistor_index)
                .zip(circuit.resistor_branches.node_neg.get(resistor_index))
                .zip(circuit.resistor_branches.resistances.get(resistor_index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA branch-form resistor '{name}' has incomplete terminal/value storage"
                    ))
                })?;
            let branch_ordinal = *circuit
                .resistor_branches
                .branch_indices
                .get(resistor_index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA branch-form resistor '{name}' is missing its canonical branch ordinal"
                    ))
                })?;
            let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA branch-form resistor '{name}' has invalid branch ordinal 0"
                ))
            })?;
            let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA branch-form resistor '{name}' has branch ordinal {branch_ordinal}, outside 1..={branch_count}"
                ))
            })?;
            if slot
                .replace(PeriodicMnaRegistration::Resistor(resistor_index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA branch ordinal {branch_ordinal} is assigned more than once"
                )));
            }
        }

        for vcvs_index in 0..circuit.vcvs.len() {
            let name = circuit.vcvs.names.get(vcvs_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA VCVS storage is missing name row {vcvs_index}"
                ))
            })?;
            circuit
                .vcvs
                .node_pos
                .get(vcvs_index)
                .zip(circuit.vcvs.node_neg.get(vcvs_index))
                .zip(circuit.vcvs.ctrl_pos.get(vcvs_index))
                .zip(circuit.vcvs.ctrl_neg.get(vcvs_index))
                .zip(circuit.vcvs.gains.get(vcvs_index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA VCVS '{name}' has incomplete terminal/control/value storage"
                    ))
                })?;
            let branch_ordinal = *circuit.vcvs.branch_indices.get(vcvs_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA VCVS '{name}' is missing its canonical branch ordinal"
                ))
            })?;
            let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA VCVS '{name}' has invalid branch ordinal 0"
                ))
            })?;
            let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA VCVS '{name}' has branch ordinal {branch_ordinal}, outside 1..={branch_count}"
                ))
            })?;
            if slot
                .replace(PeriodicMnaRegistration::Vcvs(vcvs_index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA branch ordinal {branch_ordinal} is assigned more than once"
                )));
            }
        }

        for ccvs_index in 0..circuit.ccvs.len() {
            let name = circuit.ccvs.names.get(ccvs_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA CCVS storage is missing name row {ccvs_index}"
                ))
            })?;
            circuit
                .ccvs
                .node_pos
                .get(ccvs_index)
                .zip(circuit.ccvs.node_neg.get(ccvs_index))
                .zip(circuit.ccvs.ctrl_branch.get(ccvs_index))
                .zip(circuit.ccvs.transresistances.get(ccvs_index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA CCVS '{name}' has incomplete terminal/control/value storage"
                    ))
                })?;
            let branch_ordinal = *circuit.ccvs.branch_indices.get(ccvs_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA CCVS '{name}' is missing its canonical branch ordinal"
                ))
            })?;
            let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA CCVS '{name}' has invalid branch ordinal 0"
                ))
            })?;
            let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA CCVS '{name}' has branch ordinal {branch_ordinal}, outside 1..={branch_count}"
                ))
            })?;
            if slot
                .replace(PeriodicMnaRegistration::Ccvs(ccvs_index))
                .is_some()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA branch ordinal {branch_ordinal} is assigned more than once"
                )));
            }
        }

        // A multi-winding binding may either own otherwise-unassigned
        // canonical winding branches or overlay standalone inductor branches.
        // In both cases each self term has exactly one owner; only mutual
        // off-diagonals are added after the complete registry is established.
        for (binding_index, binding) in circuit.multi_winding_transformers.iter().enumerate() {
            let device = &binding.device;
            let winding_count = device.num_windings();
            if binding.branch_ordinals.len() != winding_count {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA transformer '{}' has malformed winding/matrix cardinality",
                    device.name
                )));
            }
            for winding_index in 0..winding_count {
                let branch_ordinal = binding.branch_ordinals[winding_index];
                let slot_index = branch_ordinal.checked_sub(1).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA transformer '{}' winding {} has invalid branch ordinal 0",
                        device.name,
                        winding_index + 1
                    ))
                })?;
                let slot = registrations.get_mut(slot_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA transformer '{}' winding {} has branch ordinal {branch_ordinal}, outside 1..={branch_count}",
                        device.name,
                        winding_index + 1
                    ))
                })?;
                match slot {
                    None => {
                        *slot = Some(PeriodicMnaRegistration::TransformerWinding(
                            binding_index,
                            winding_index,
                        ));
                    }
                    Some(PeriodicMnaRegistration::Inductor(inductor_index)) => {
                        if circuit.inductors.node_pos[*inductor_index]
                            != device.nodes()[winding_index].0
                            || circuit.inductors.node_neg[*inductor_index]
                                != device.nodes()[winding_index].1
                            || circuit.inductors.inductances[*inductor_index]
                                != device.inductances()[winding_index]
                        {
                            return Err(SimulationError::Circuit(format!(
                                "periodic MNA transformer '{}' winding {} disagrees with standalone inductor branch {branch_ordinal}",
                                device.name,
                                winding_index + 1
                            )));
                        }
                    }
                    Some(_) => {
                        return Err(SimulationError::Circuit(format!(
                            "periodic MNA transformer '{}' winding {} aliases a non-inductor or another transformer branch at ordinal {branch_ordinal}",
                            device.name,
                            winding_index + 1
                        )));
                    }
                }
            }
        }

        for (line_index, line) in circuit.tlines.iter().enumerate() {
            if line.has_txl_runtime() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA transmission line '{}' uses native TXL state that does not retain exact physical frequency-domain RLGC data",
                    line.name
                )));
            }
            if !line.is_memoryless_two_port()
                && !line.is_distortionless()
                && line.ltra_ac_total_rlc().is_none()
                && (line.attenuation() != 1.0
                    || line.loss_time_constant() != 0.0
                    || line.dc_series_resistance() != 0.0
                    || line.has_distributed_rlgc())
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA transmission line '{}' retains only a lossy approximation rather than exact physical frequency-domain data",
                    line.name
                )));
            }
            let branches = line
                .zero_length_branch_ordinals()
                .or_else(|| line.rg_branch_ordinals())
                .or_else(|| line.ltra_branch_ordinals());
            let Some((branch1, branch2)) = branches else {
                continue;
            };
            if branch1 == branch2 {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA transmission line '{}' aliases both ports on branch ordinal {branch1}",
                    line.name
                )));
            }
            for (port, ordinal) in [(0, branch1), (1, branch2)] {
                let slot = ordinal
                    .checked_sub(1)
                    .and_then(|index| registrations.get_mut(index))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "periodic MNA transmission line '{}' port {} has branch ordinal {ordinal}, outside 1..={branch_count}",
                            line.name,
                            port + 1
                        ))
                    })?;
                if slot
                    .replace(PeriodicMnaRegistration::TlinePort(line_index, port))
                    .is_some()
                {
                    return Err(SimulationError::Circuit(format!(
                        "periodic MNA transmission line '{}' port {} duplicates canonical branch ordinal {ordinal}",
                        line.name,
                        port + 1
                    )));
                }
            }
            tline_branches[line_index] = Some((branch1, branch2));
        }

        for (line_index, line) in circuit.coupled_tlines.iter().enumerate() {
            if line.lossless_frequency_data().is_none() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA coupled line '{}' is lossy; its retained modal state does not preserve the full physical RLGC matrices required for an exact frequency-domain operator",
                    line.name
                )));
            }
            let Some(branches) = line.native_branch_ordinals() else {
                continue;
            };
            let mut near = Vec::with_capacity(line.conductors());
            let mut far = Vec::with_capacity(line.conductors());
            for conductor in 0..line.conductors() {
                let (near_ordinal, far_ordinal) = branches.conductor(conductor).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA coupled line '{}' is missing branch topology for conductor {}",
                        line.name,
                        conductor + 1
                    ))
                })?;
                for (near_end, ordinal) in [(true, near_ordinal), (false, far_ordinal)] {
                    let slot = ordinal
                        .checked_sub(1)
                        .and_then(|index| registrations.get_mut(index))
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "periodic MNA coupled line '{}' conductor {} branch ordinal {ordinal} is outside 1..={branch_count}",
                                line.name,
                                conductor + 1
                            ))
                        })?;
                    if slot
                        .replace(PeriodicMnaRegistration::CplPort(
                            line_index, near_end, conductor,
                        ))
                        .is_some()
                    {
                        return Err(SimulationError::Circuit(format!(
                            "periodic MNA coupled line '{}' conductor {} duplicates canonical branch ordinal {ordinal}",
                            line.name,
                            conductor + 1
                        )));
                    }
                }
                near.push(near_ordinal);
                far.push(far_ordinal);
            }
            cpl_branches[line_index] = Some((near, far));
        }

        for (nport_index, nport) in circuit.nports.iter().enumerate() {
            for (port, &ordinal) in nport.branches.iter().enumerate() {
                let slot = ordinal
                    .checked_sub(1)
                    .and_then(|index| registrations.get_mut(index))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "periodic MNA N-port '{}' port {} has branch ordinal {ordinal}, outside 1..={branch_count}",
                            nport.name,
                            port + 1
                        ))
                    })?;
                if slot
                    .replace(PeriodicMnaRegistration::NPortPort(nport_index, port))
                    .is_some()
                {
                    return Err(SimulationError::Circuit(format!(
                        "periodic MNA N-port '{}' port {} duplicates canonical branch ordinal {ordinal}",
                        nport.name,
                        port + 1
                    )));
                }
            }
        }

        for (index, bjt) in circuit.bjts.devices.iter().enumerate() {
            if let Some(matrix_node) = bjt.mna_rbi_branch_matrix_node(circuit.num_nodes()) {
                let ordinal = matrix_node - circuit.num_nodes();
                let slot = ordinal
                    .checked_sub(1)
                    .and_then(|index| registrations.get_mut(index))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "BJT '{}' has an invalid periodic RBI branch",
                            bjt.name
                        ))
                    })?;
                if slot
                    .replace(PeriodicMnaRegistration::BjtBase(index))
                    .is_some()
                {
                    return Err(SimulationError::Circuit(format!(
                        "BJT '{}' duplicates a periodic MNA branch",
                        bjt.name
                    )));
                }
            }
        }

        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            for &ordinal in device.branches.iter().filter(|&&ordinal| ordinal > 0) {
                let slot = ordinal
                    .checked_sub(1)
                    .and_then(|index| registrations.get_mut(index))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "generated Verilog-A device '{}' has an invalid periodic branch",
                            device.instance_name
                        ))
                    })?;
                if slot
                    .replace(PeriodicMnaRegistration::GeneratedVerilogA)
                    .is_some()
                {
                    return Err(SimulationError::Circuit(format!(
                        "generated Verilog-A device '{}' duplicates a periodic MNA branch",
                        device.instance_name
                    )));
                }
            }
        }

        for (slot_index, registration) in registrations.into_iter().enumerate() {
            let branch_ordinal = slot_index.checked_add(1).ok_or_else(|| {
                SimulationError::Circuit(
                    "periodic MNA branch ordinal exceeds this platform".to_string(),
                )
            })?;
            match registration.ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA canonical branch ordinal {branch_ordinal} is unassigned"
                ))
            })? {
                PeriodicMnaRegistration::Capacitor(index) => {
                    let name = &canonical_branch_names[slot_index];
                    let stamp = circuit.capacitors.stamps[index];
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            stamp.pp.row,
                            stamp.nn.row,
                            branch_ordinal,
                            name,
                        )
                        .map_err(super::hb_kernel_error)?;
                    if circuit.capacitors.value_expressions[index].is_none() {
                        solver
                            .try_add_exact_periodic_network(ExactPeriodicNetwork::Capacitor {
                                name: name.clone(),
                                node_pos: stamp.pp.row,
                                node_neg: stamp.nn.row,
                                branch: circuit.num_nodes() + slot_index,
                                capacitance: circuit.capacitors.capacitances[index],
                            })
                            .map_err(super::hb_kernel_error)?;
                    }
                }
                PeriodicMnaRegistration::BjtBase(index) => {
                    let bjt = &circuit.bjts.devices[index];
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            bjt.node_bx,
                            bjt.node_bi,
                            branch_ordinal,
                            &canonical_branch_names[slot_index],
                        )
                        .map_err(super::hb_kernel_error)?;
                }
                #[cfg(feature = "veriloga-builtins-base")]
                PeriodicMnaRegistration::GeneratedVerilogA => {
                    solver
                        .try_add_periodic_device_branch(
                            branch_ordinal,
                            &canonical_branch_names[slot_index],
                        )
                        .map_err(super::hb_kernel_error)?;
                }
                PeriodicMnaRegistration::BehavioralVoltage(source_index) => {
                    let source = &circuit.behavioral_sources.voltage_sources[source_index];
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            source.node_pos,
                            source.node_neg,
                            branch_ordinal,
                            &source.name,
                        )
                        .map_err(super::hb_kernel_error)?;
                    let row = circuit.num_nodes() + branch_ordinal - 1;
                    for (node, sign) in [(source.node_pos, 1.0), (source.node_neg, -1.0)] {
                        if node > 0 {
                            solver
                                .try_add_exact_mna_static_entry(row, node - 1, sign, &source.name)
                                .map_err(super::hb_kernel_error)?;
                        }
                    }
                }
                PeriodicMnaRegistration::VoltageSource(source_index) => {
                    let name = &circuit.voltage_sources.names[source_index];
                    solver
                        .try_add_periodic_voltage_source_branch(
                            circuit.voltage_sources.node_pos[source_index],
                            circuit.voltage_sources.node_neg[source_index],
                            source_index,
                            branch_ordinal,
                            name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA voltage-source registration failed: {error}"
                            ))
                        })?;
                }
                PeriodicMnaRegistration::Inductor(inductor_index) => {
                    let name = &circuit.inductors.names[inductor_index];
                    solver
                        .try_add_periodic_inductor_branch(
                            circuit.inductors.node_pos[inductor_index],
                            circuit.inductors.node_neg[inductor_index],
                            circuit.inductors.inductances[inductor_index],
                            branch_ordinal,
                            name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA inductor registration failed: {error}"
                            ))
                        })?;
                }
                PeriodicMnaRegistration::TransformerWinding(binding_index, winding_index) => {
                    let binding = &circuit.multi_winding_transformers[binding_index];
                    let device = &binding.device;
                    let name = format!("{}#{}", device.name, winding_index + 1);
                    solver
                        .try_add_periodic_inductor_branch(
                            device.nodes()[winding_index].0,
                            device.nodes()[winding_index].1,
                            device.inductances()[winding_index],
                            branch_ordinal,
                            &name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA transformer-winding registration failed: {error}"
                            ))
                        })?;
                }
                PeriodicMnaRegistration::TlinePort(line_index, port) => {
                    let line = &circuit.tlines[line_index];
                    let (node_pos, node_neg) = if port == 0 {
                        (line.node1_pos, line.node1_neg)
                    } else {
                        (line.node2_pos, line.node2_neg)
                    };
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            node_pos,
                            node_neg,
                            branch_ordinal,
                            &canonical_branch_names[slot_index],
                        )
                        .map_err(super::hb_kernel_error)?;
                }
                PeriodicMnaRegistration::NPortPort(nport_index, port) => {
                    let (node_pos, node_neg) = circuit.nports[nport_index].terminals[port];
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            node_pos,
                            node_neg,
                            branch_ordinal,
                            &canonical_branch_names[slot_index],
                        )
                        .map_err(super::hb_kernel_error)?;
                }
                PeriodicMnaRegistration::CplPort(line_index, near_end, conductor) => {
                    let line = &circuit.coupled_tlines[line_index];
                    let (node_pos, node_neg) = if near_end {
                        (line.near_nodes[conductor], line.near_ref)
                    } else {
                        (line.far_nodes[conductor], line.far_ref)
                    };
                    solver
                        .try_add_periodic_constitutive_port_branch(
                            node_pos,
                            node_neg,
                            branch_ordinal,
                            &canonical_branch_names[slot_index],
                        )
                        .map_err(super::hb_kernel_error)?;
                }
                PeriodicMnaRegistration::Resistor(resistor_index) => {
                    let name = &circuit.resistor_branches.names[resistor_index];
                    solver
                        .try_add_periodic_resistor_branch(
                            circuit.resistor_branches.node_pos[resistor_index],
                            circuit.resistor_branches.node_neg[resistor_index],
                            circuit.resistor_branches.resistances[resistor_index],
                            circuit.resistor_branches.small_signal_resistances[resistor_index],
                            branch_ordinal,
                            name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA branch-form resistor registration failed: {error}"
                            ))
                        })?;
                }
                PeriodicMnaRegistration::Vcvs(vcvs_index) => {
                    let name = &circuit.vcvs.names[vcvs_index];
                    solver
                        .try_add_periodic_controlled_voltage_source_branch(
                            circuit.vcvs.node_pos[vcvs_index],
                            circuit.vcvs.node_neg[vcvs_index],
                            branch_ordinal,
                            name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA VCVS registration failed: {error}"
                            ))
                        })?;
                }
                PeriodicMnaRegistration::Ccvs(ccvs_index) => {
                    let name = &circuit.ccvs.names[ccvs_index];
                    solver
                        .try_add_periodic_controlled_voltage_source_branch(
                            circuit.ccvs.node_pos[ccvs_index],
                            circuit.ccvs.node_neg[ccvs_index],
                            branch_ordinal,
                            name,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "periodic MNA CCVS registration failed: {error}"
                            ))
                        })?;
                }
            }
        }

        // Branchless delay-line and floating-reference CPL devices receive
        // solver-local port-current unknowns after every authored canonical
        // branch, preserving authored ordering as an exact prefix.
        for (line_index, line) in circuit.tlines.iter().enumerate() {
            if tline_branches[line_index].is_some() {
                continue;
            }
            let branch1 = solver.exact_mna_branches().len() + 1;
            solver
                .try_add_periodic_constitutive_port_branch(
                    line.node1_pos,
                    line.node1_neg,
                    branch1,
                    &format!("{}#port1", line.name),
                )
                .map_err(super::hb_kernel_error)?;
            let branch2 = solver.exact_mna_branches().len() + 1;
            solver
                .try_add_periodic_constitutive_port_branch(
                    line.node2_pos,
                    line.node2_neg,
                    branch2,
                    &format!("{}#port2", line.name),
                )
                .map_err(super::hb_kernel_error)?;
            tline_branches[line_index] = Some((branch1, branch2));
        }
        for (line_index, line) in circuit.coupled_tlines.iter().enumerate() {
            if cpl_branches[line_index].is_some() {
                continue;
            }
            let mut near = Vec::with_capacity(line.conductors());
            let mut far = Vec::with_capacity(line.conductors());
            for conductor in 0..line.conductors() {
                let ordinal = solver.exact_mna_branches().len() + 1;
                solver
                    .try_add_periodic_constitutive_port_branch(
                        line.near_nodes[conductor],
                        line.near_ref,
                        ordinal,
                        &format!("{}#near[{}]", line.name, conductor + 1),
                    )
                    .map_err(super::hb_kernel_error)?;
                near.push(ordinal);
            }
            for conductor in 0..line.conductors() {
                let ordinal = solver.exact_mna_branches().len() + 1;
                solver
                    .try_add_periodic_constitutive_port_branch(
                        line.far_nodes[conductor],
                        line.far_ref,
                        ordinal,
                        &format!("{}#far[{}]", line.name, conductor + 1),
                    )
                    .map_err(super::hb_kernel_error)?;
                far.push(ordinal);
            }
            cpl_branches[line_index] = Some((near, far));
        }

        let branch_index = |ordinal: usize| circuit.num_nodes() + ordinal - 1;
        for (line_index, line) in circuit.tlines.iter().enumerate() {
            let (branch1, branch2) = tline_branches[line_index].ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA transmission line '{}' did not receive complete port branches",
                    line.name
                ))
            })?;
            // The RG two-port is frequency independent, so its complete branch
            // rows go in as static MNA entries rather than as a distributed
            // network evaluated per harmonic. Its ports are still canonical
            // `ConstitutivePort` branches, which contribute their nodal KCL
            // incidence and leave the branch rows to those entries.
            if let Some(two_port) = line.ltra_rg_two_port() {
                let (row1, row2) = (branch_index(branch1), branch_index(branch2));
                let node = |terminal: usize| terminal.checked_sub(1);
                let mut entry =
                    |row: usize, column: usize, value: Value| -> Result<(), SimulationError> {
                        solver
                            .try_add_exact_mna_static_entry(row, column, value, &line.name)
                            .map_err(|error| SimulationError::Circuit(error.to_string()))
                    };
                for (column, value) in [
                    (node(line.node1_pos), 1.0),
                    (node(line.node1_neg), -1.0),
                    (node(line.node2_pos), -two_port.cosh_theta()),
                    (node(line.node2_neg), two_port.cosh_theta()),
                ] {
                    if let Some(column) = column {
                        entry(row1, column, value)?;
                    }
                }
                entry(row1, row2, two_port.transfer_impedance())?;
                for (column, value) in [
                    (node(line.node2_pos), -two_port.transfer_admittance()),
                    (node(line.node2_neg), two_port.transfer_admittance()),
                ] {
                    if let Some(column) = column {
                        entry(row2, column, value)?;
                    }
                }
                entry(row2, row1, 1.0)?;
                entry(row2, row2, two_port.cosh_theta())?;
                continue;
            }
            let network = if line.is_zero_length_pass_through() {
                ExactPeriodicNetwork::ScalarWave {
                    name: line.name.clone(),
                    node1_pos: line.node1_pos,
                    node1_neg: line.node1_neg,
                    node2_pos: line.node2_pos,
                    node2_neg: line.node2_neg,
                    branch1: branch_index(branch1),
                    branch2: branch_index(branch2),
                    impedance: line.impedance(),
                    delay: 0.0,
                    attenuation: 1.0,
                }
            } else if let Some((ltot, ctot, rtot)) = line.ltra_ac_total_rlc() {
                ExactPeriodicNetwork::ScalarLtra {
                    name: line.name.clone(),
                    node1_pos: line.node1_pos,
                    node1_neg: line.node1_neg,
                    node2_pos: line.node2_pos,
                    node2_neg: line.node2_neg,
                    branch1: branch_index(branch1),
                    branch2: branch_index(branch2),
                    total_inductance: ltot,
                    total_capacitance: ctot,
                    total_resistance: rtot,
                }
            } else {
                ExactPeriodicNetwork::ScalarWave {
                    name: line.name.clone(),
                    node1_pos: line.node1_pos,
                    node1_neg: line.node1_neg,
                    node2_pos: line.node2_pos,
                    node2_neg: line.node2_neg,
                    branch1: branch_index(branch1),
                    branch2: branch_index(branch2),
                    impedance: line.impedance(),
                    delay: line.delay(),
                    attenuation: line.attenuation(),
                }
            };
            solver
                .try_add_exact_periodic_network(network)
                .map_err(super::hb_kernel_error)?;
        }
        for (line_index, line) in circuit.coupled_tlines.iter().enumerate() {
            let data = line.lossless_frequency_data().ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA coupled line '{}' has no exact lossless modal data",
                    line.name
                ))
            })?;
            let (near, far) = cpl_branches[line_index].as_ref().ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic MNA coupled line '{}' did not receive complete port branches",
                    line.name
                ))
            })?;
            solver
                .try_add_exact_periodic_network(ExactPeriodicNetwork::LosslessCpl {
                    name: line.name.clone(),
                    near_nodes: line.near_nodes.clone(),
                    far_nodes: line.far_nodes.clone(),
                    near_ref: line.near_ref,
                    far_ref: line.far_ref,
                    near_branches: near.iter().map(|ordinal| branch_index(*ordinal)).collect(),
                    far_branches: far.iter().map(|ordinal| branch_index(*ordinal)).collect(),
                    voltage_transform: data.voltage_transform,
                    current_transform: data.current_transform,
                    modal_impedances: data.modal_impedances,
                    modal_delays: data.modal_delays,
                })
                .map_err(super::hb_kernel_error)?;
        }
        for nport in &circuit.nports {
            solver
                .try_add_exact_periodic_network(ExactPeriodicNetwork::NPort {
                    port: std::sync::Arc::new(nport.clone()),
                    branches: nport
                        .branches
                        .iter()
                        .map(|ordinal| branch_index(*ordinal))
                        .collect(),
                })
                .map_err(super::hb_kernel_error)?;
        }
        self.hb_stamp_controlled_sources(circuit, solver, branch_count)?;
        self.hb_stamp_mutual_inductances(circuit, solver, branch_count)?;
        Ok(())
    }

    /// Validate authored magnetic topology and stamp each mutual inductance
    /// once into the augmented exact-MNA branch block.
    fn hb_stamp_mutual_inductances(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        branch_count: usize,
    ) -> Result<(), SimulationError> {
        let num_nodes = circuit.num_nodes();
        let branch_index = |ordinal: usize| num_nodes + ordinal - 1;
        let mut inductor_by_branch = vec![None; branch_count];
        for (inductor_index, &ordinal) in circuit.inductors.branch_indices.iter().enumerate() {
            let slot = ordinal
                .checked_sub(1)
                .and_then(|index| inductor_by_branch.get_mut(index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic mutual-inductance inductor '{}' has invalid branch ordinal {ordinal}",
                        circuit
                            .inductors
                            .names
                            .get(inductor_index)
                            .map(String::as_str)
                            .unwrap_or("<missing>")
                    ))
                })?;
            if slot.replace(inductor_index).is_some() {
                return Err(SimulationError::Circuit(format!(
                    "periodic mutual-inductance topology assigns inductor branch ordinal {ordinal} more than once"
                )));
            }
        }

        // The authored K records are retained after builder resolution. Prove
        // that every requested pair has exactly one derived runtime overlay,
        // without numerically stamping the retained record a second time.
        let mut windings = if circuit.couplings.is_empty() {
            crate::engine::builder::WindingIndex::default()
        } else {
            crate::engine::builder::WindingIndex::new(&circuit.inductors.names)
        };
        let mut overlays =
            std::collections::HashMap::with_capacity(circuit.coupled_inductor_pairs.len());
        for binding in &circuit.coupled_inductor_pairs {
            let a = binding.branch1_ordinal;
            let b = binding.branch2_ordinal;
            let (_, count) = overlays
                .entry((a.min(b), a.max(b)))
                .or_insert((binding, 0usize));
            *count += 1;
        }
        let mut indices = Vec::new();
        for coupling in &circuit.couplings {
            if coupling.name.trim().is_empty() || coupling.inductor_names.len() < 2 {
                return Err(SimulationError::Circuit(format!(
                    "periodic mutual coupling '{}' names fewer than two inductors",
                    coupling.name
                )));
            }
            indices.clear();
            for inductor_name in &coupling.inductor_names {
                let index = windings.find(inductor_name)?.ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic mutual coupling '{}' references missing inductor '{}'",
                        coupling.name, inductor_name
                    ))
                })?;
                if indices.contains(&index) {
                    return Err(SimulationError::Circuit(format!(
                        "periodic mutual coupling '{}' repeats inductor '{}'",
                        coupling.name, inductor_name
                    )));
                }
                indices.push(index);
            }
            for left in 0..indices.len() {
                for right in (left + 1)..indices.len() {
                    let i = indices[left];
                    let j = indices[right];
                    let ordinal_i = circuit.inductors.branch_indices[i];
                    let ordinal_j = circuit.inductors.branch_indices[j];
                    let overlay = overlays
                        .get(&(ordinal_i.min(ordinal_j), ordinal_i.max(ordinal_j)))
                        .filter(|(binding, _)| {
                            binding.device.name.eq_ignore_ascii_case(&coupling.name)
                        });
                    let Some(&(binding, 1)) = overlay else {
                        return Err(SimulationError::Circuit(format!(
                            "periodic mutual coupling '{}' pair ('{}', '{}') resolves to {} runtime overlays; expected exactly one",
                            coupling.name,
                            circuit.inductors.names[i],
                            circuit.inductors.names[j],
                            overlay.map_or(0, |(_, count)| *count)
                        )));
                    };
                    let expected = coupling.mutual_inductance(
                        circuit.inductors.inductances[i],
                        circuit.inductors.inductances[j],
                    );
                    let actual = binding.device.m;
                    let tolerance =
                        32.0 * Value::EPSILON * expected.abs().max(actual.abs()).max(1.0);
                    if !actual.is_finite() || (actual - expected).abs() > tolerance {
                        return Err(SimulationError::Circuit(format!(
                            "periodic mutual coupling '{}' pair ('{}', '{}') has runtime mutual inductance {actual}, expected {expected}",
                            coupling.name, circuit.inductors.names[i], circuit.inductors.names[j]
                        )));
                    }
                }
            }
        }

        for binding in &circuit.coupled_inductor_pairs {
            let device = &binding.device;
            let ordinal1 = binding.branch1_ordinal;
            let ordinal2 = binding.branch2_ordinal;
            if ordinal1 == ordinal2 {
                return Err(SimulationError::Circuit(format!(
                    "periodic mutual pair '{}' aliases branch ordinal {ordinal1} on both windings",
                    device.name
                )));
            }
            let inductor1 = ordinal1
                .checked_sub(1)
                .and_then(|index| inductor_by_branch.get(index))
                .and_then(|index| *index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic mutual pair '{}' has missing first inductor control branch ordinal {ordinal1}",
                        device.name
                    ))
                })?;
            let inductor2 = ordinal2
                .checked_sub(1)
                .and_then(|index| inductor_by_branch.get(index))
                .and_then(|index| *index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic mutual pair '{}' has missing second inductor control branch ordinal {ordinal2}",
                        device.name
                    ))
                })?;
            if circuit.inductors.node_pos[inductor1] != device.node1_pos
                || circuit.inductors.node_neg[inductor1] != device.node1_neg
                || circuit.inductors.inductances[inductor1] != device.l1
                || circuit.inductors.node_pos[inductor2] != device.node2_pos
                || circuit.inductors.node_neg[inductor2] != device.node2_neg
                || circuit.inductors.inductances[inductor2] != device.l2
                || !device.m.is_finite()
            {
                return Err(SimulationError::Circuit(format!(
                    "periodic mutual pair '{}' disagrees with its canonical inductor branches",
                    device.name
                )));
            }
            for (row, column) in [(ordinal1, ordinal2), (ordinal2, ordinal1)] {
                solver
                    .try_add_exact_mna_inductance_entry(
                        branch_index(row),
                        branch_index(column),
                        device.m,
                        &device.name,
                    )
                    .map_err(super::hb_kernel_error)?;
            }
        }

        for binding in &circuit.multi_winding_transformers {
            let device = &binding.device;
            let winding_count = device.num_windings();
            if device.name.trim().is_empty() || binding.branch_ordinals.len() != winding_count {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA transformer '{}' has malformed winding/matrix cardinality",
                    device.name
                )));
            }
            for winding in 0..winding_count {
                let (pos, neg) = device.nodes()[winding];
                let ordinal = binding.branch_ordinals[winding];
                let expected_matrix_branch = num_nodes.checked_add(ordinal).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic MNA transformer '{}' winding {} branch index exceeds this platform",
                        device.name,
                        winding + 1
                    ))
                })?;
                if pos > num_nodes
                    || neg > num_nodes
                    || pos == neg
                    || device.branches()[winding] != Some(expected_matrix_branch)
                {
                    return Err(SimulationError::Circuit(format!(
                        "periodic MNA transformer '{}' winding {} has malformed terminals, inductance, or canonical branch binding",
                        device.name,
                        winding + 1
                    )));
                }
                if binding.branch_ordinals[..winding].contains(&ordinal) {
                    return Err(SimulationError::Circuit(format!(
                        "periodic MNA transformer '{}' repeats branch ordinal {ordinal}",
                        device.name
                    )));
                }
                for column in 0..winding_count {
                    if winding != column {
                        let mutual = device.mutual_inductance(winding, column);
                        solver
                            .try_add_exact_mna_inductance_entry(
                                branch_index(ordinal),
                                branch_index(binding.branch_ordinals[column]),
                                mutual,
                                &device.name,
                            )
                            .map_err(super::hb_kernel_error)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn hb_stamp_controlled_sources(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        branch_count: usize,
    ) -> Result<(), SimulationError> {
        let num_nodes = circuit.num_nodes();
        let checked_node = |name: &str, role: &str, node: usize| {
            if node <= num_nodes {
                Ok(node)
            } else {
                Err(SimulationError::Circuit(format!(
                    "periodic MNA controlled source '{name}' has {role} node {node} outside 0..={num_nodes}"
                )))
            }
        };
        let checked_branch = |name: &str, role: &str, branch: usize| {
            if (1..=branch_count).contains(&branch) {
                Ok(branch)
            } else {
                Err(SimulationError::Circuit(format!(
                    "periodic MNA controlled source '{name}' has missing or invalid {role} branch ordinal {branch}; expected 1..={branch_count}"
                )))
            }
        };
        let branch_index = |ordinal: usize| num_nodes + ordinal - 1;

        if circuit.vccs.names.len() != circuit.vccs.node_pos.len()
            || circuit.vccs.names.len() != circuit.vccs.node_neg.len()
            || circuit.vccs.names.len() != circuit.vccs.ctrl_pos.len()
            || circuit.vccs.names.len() != circuit.vccs.ctrl_neg.len()
            || circuit.vccs.names.len() != circuit.vccs.transconductances.len()
        {
            return Err(SimulationError::Circuit(
                "periodic MNA VCCS storage is misaligned".to_string(),
            ));
        }
        for index in 0..circuit.vccs.len() {
            let name = &circuit.vccs.names[index];
            checked_node(name, "positive output", circuit.vccs.node_pos[index])?;
            checked_node(name, "negative output", circuit.vccs.node_neg[index])?;
            checked_node(name, "positive control", circuit.vccs.ctrl_pos[index])?;
            checked_node(name, "negative control", circuit.vccs.ctrl_neg[index])?;
            let gm = circuit.vccs.transconductances[index];
            if !gm.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA VCCS '{name}' has non-finite transconductance"
                )));
            }
            for (row, column, coefficient) in circuit.vccs.conductance_entries(index) {
                if row > 0 && column > 0 {
                    solver.add_conductance(row - 1, column - 1, coefficient);
                }
            }
        }

        for index in 0..circuit.vcvs.len() {
            let name = &circuit.vcvs.names[index];
            let cp = checked_node(name, "positive control", circuit.vcvs.ctrl_pos[index])?;
            let cn = checked_node(name, "negative control", circuit.vcvs.ctrl_neg[index])?;
            let branch = checked_branch(name, "output", circuit.vcvs.branch_indices[index])?;
            let gain = circuit.vcvs.gains[index];
            if !gain.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA VCVS '{name}' has non-finite gain"
                )));
            }
            for (control, coefficient) in [(cp, -gain), (cn, gain)] {
                if control > 0 {
                    solver
                        .try_add_exact_mna_static_entry(
                            branch_index(branch),
                            control - 1,
                            coefficient,
                            name,
                        )
                        .map_err(super::hb_kernel_error)?;
                }
            }
        }

        if circuit.cccs.names.len() != circuit.cccs.node_pos.len()
            || circuit.cccs.names.len() != circuit.cccs.node_neg.len()
            || circuit.cccs.names.len() != circuit.cccs.ctrl_branch.len()
            || circuit.cccs.names.len() != circuit.cccs.gains.len()
        {
            return Err(SimulationError::Circuit(
                "periodic MNA CCCS storage is misaligned".to_string(),
            ));
        }
        for index in 0..circuit.cccs.len() {
            let name = &circuit.cccs.names[index];
            let np = checked_node(name, "positive output", circuit.cccs.node_pos[index])?;
            let nn = checked_node(name, "negative output", circuit.cccs.node_neg[index])?;
            let control = checked_branch(name, "control", circuit.cccs.ctrl_branch[index])?;
            let gain = circuit.cccs.gains[index];
            if !gain.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA CCCS '{name}' has non-finite gain"
                )));
            }
            for (output, coefficient) in [(np, gain), (nn, -gain)] {
                if output > 0 {
                    solver
                        .try_add_exact_mna_static_entry(
                            output - 1,
                            branch_index(control),
                            coefficient,
                            name,
                        )
                        .map_err(super::hb_kernel_error)?;
                }
            }
        }

        for index in 0..circuit.ccvs.len() {
            let name = &circuit.ccvs.names[index];
            let output = checked_branch(name, "output", circuit.ccvs.branch_indices[index])?;
            let control = checked_branch(name, "control", circuit.ccvs.ctrl_branch[index])?;
            let rm = circuit.ccvs.transresistances[index];
            if !rm.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "periodic MNA CCVS '{name}' has non-finite transresistance"
                )));
            }
            solver
                .try_add_exact_mna_static_entry(
                    branch_index(output),
                    branch_index(control),
                    -rm,
                    name,
                )
                .map_err(super::hb_kernel_error)?;
        }
        Ok(())
    }

    /// Stamp ideal voltage sources into HB solver using MNA branch equations.
    pub(in crate::engine::hb) fn hb_stamp_voltage_sources(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        config: &HbConfig,
        drive_tones: &[HbDriveTone],
    ) -> Result<(), SimulationError> {
        for i in 0..circuit.voltage_sources.len() {
            if circuit.is_part_tie(i) {
                continue;
            }
            let np = circuit.voltage_sources.node_pos[i];
            let nn = circuit.voltage_sources.node_neg[i];
            let dc = circuit.voltage_sources.dc_values[i];
            let spec = circuit
                .voltage_sources
                .source_specs
                .get(i)
                .and_then(|s| s.as_ref());
            let source_name = circuit
                .voltage_sources
                .names
                .get(i)
                .map(|name| name.as_str())
                .unwrap_or("");
            let harmonics = Self::hb_drive_harmonics_for_source(drive_tones, source_name);
            let spectrum =
                Self::hb_source_spectrum(dc, spec, config, &harmonics, self.config.spice_dialect)?;
            solver
                .try_add_named_voltage_source_branch_harmonics(
                    np,
                    nn,
                    spectrum.dc,
                    &spectrum.harmonics,
                    source_name,
                )
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "HB voltage-source registration failed: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    /// Stamp current sources into HB solver: each source's bias into harmonic
    /// 0 and its waveform's harmonics where a drive tone reaches it.
    pub(in crate::engine::hb) fn hb_stamp_current_sources(
        &self,
        circuit: &CircuitData,
        solver: &mut HbSolver,
        config: &HbConfig,
        drive_tones: &[HbDriveTone],
    ) -> Result<(), SimulationError> {
        for (row, current) in Self::hb_part_tie_currents(circuit) {
            solver.add_dc_source(row, current);
        }
        for i in 0..circuit.current_sources.len() {
            let np = circuit.current_sources.node_pos[i];
            let nn = circuit.current_sources.node_neg[i];
            let dc = circuit.current_sources.dc_values[i];
            let spec = circuit
                .current_sources
                .source_specs
                .get(i)
                .and_then(|s| s.as_ref());
            let source_name = circuit
                .current_sources
                .names
                .get(i)
                .map(|name| name.as_str())
                .unwrap_or("");
            let harmonics = Self::hb_drive_harmonics_for_source(drive_tones, source_name);
            let spectrum =
                Self::hb_source_spectrum(dc, spec, config, &harmonics, self.config.spice_dialect)?;

            if np == nn {
                continue;
            }
            // Stamp DC component (harmonic 0)
            if np > 0 {
                solver.add_dc_source(np - 1, -spectrum.dc); // Current leaves at + terminal
            }
            if nn > 0 {
                solver.add_dc_source(nn - 1, spectrum.dc); // Current enters at - terminal
            }

            for (harmonic, amplitude, phase) in spectrum.harmonics {
                if amplitude != 0.0 {
                    if np > 0 {
                        // Current leaves at + terminal.
                        solver.add_harmonic_source(np - 1, harmonic, -amplitude, phase);
                    }
                    if nn > 0 {
                        // Current enters at - terminal.
                        solver.add_harmonic_source(nn - 1, harmonic, amplitude, phase);
                    }
                }
            }
        }
        Ok(())
    }

    /// The constant current that, into each isolated part's tied node, puts it
    /// at the tie's level across the conductance
    /// [`Self::hb_stamp_resistors`] gives it, by matrix row.
    pub(in crate::engine::hb) fn hb_part_tie_currents(
        circuit: &CircuitData,
    ) -> impl Iterator<Item = (usize, Value)> + '_ {
        circuit
            .part_ties()
            .iter()
            .filter(|tie| tie.level != 0.0)
            .map(|tie| (tie.node - 1, tie.level * Self::HB_PART_TIE_CONDUCTANCE))
    }

    /// Stamp a two-terminal admittance (conductance or capacitance) into HB solver
    /// - is_conductance: true stamps into G matrix, false stamps into C matrix
    pub(in crate::engine::hb) fn hb_stamp_admittance(
        &self,
        solver: &mut HbSolver,
        np: usize,
        nn: usize,
        value: Value,
        is_conductance: bool,
    ) {
        if np == nn {
            return;
        }
        // Standard MNA stamp pattern for two-terminal element
        if np > 0 && nn > 0 {
            // Both nodes are non-ground
            let i = np - 1;
            let j = nn - 1;
            if is_conductance {
                solver.add_conductance(i, i, value);
                solver.add_conductance(i, j, -value);
                solver.add_conductance(j, i, -value);
                solver.add_conductance(j, j, value);
            } else {
                solver.add_capacitance(i, i, value);
                solver.add_capacitance(i, j, -value);
                solver.add_capacitance(j, i, -value);
                solver.add_capacitance(j, j, value);
            }
        } else if np > 0 {
            // nn is ground
            let i = np - 1;
            if is_conductance {
                solver.add_conductance(i, i, value);
            } else {
                solver.add_capacitance(i, i, value);
            }
        } else if nn > 0 {
            // np is ground
            let i = nn - 1;
            if is_conductance {
                solver.add_conductance(i, i, value);
            } else {
                solver.add_capacitance(i, i, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimulationConfig;
    use crate::analysis::harmonic_balance::{DC_SHORT_CONDUCTANCE, HbSolverState};
    use crate::circuit::MultiWindingTransformerBinding;
    use crate::device::{CoupledInductorPair, MultiWindingTransformer};

    #[test]
    fn hb_engine_stamps_dangling_series_rl_as_a_dc_short() {
        let netlist = Netlist::parse(
            "HB dangling series R-L DC topology\n\
             V1 source 0 1\n\
             Rsource source line 50\n\
             Cline line 0 420p\n\
             Rcable line internal 0.12\n\
             Lcable internal dangling 1.2u\n\
             .end\n",
        )
        .expect("R-L fixture parses");
        let analysis = Engine::new(SimulationConfig::default())
            .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(1))
            .expect("native HB R-L fixture solves");
        let result = &analysis.result;

        assert!(analysis.converged && result.is_valid());
        assert!(
            result.residual_norm <= 1.0e-9,
            "HB residual was {:.17e}",
            result.residual_norm
        );
        let dc = |name: &str| {
            result
                .spectral_voltages
                .iter()
                .find(|voltage| voltage.node_name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("missing HB node {name}"))
                .dc()
        };
        let source = dc("source");
        let line = dc("line");
        let internal = dc("internal");
        let dangling = dc("dangling");
        for (name, voltage) in [
            ("source", source),
            ("line", line),
            ("internal", internal),
            ("dangling", dangling),
        ] {
            assert!(
                (voltage - 1.0).abs() <= 1.0e-8,
                "{name} DC voltage was {voltage:.17e}"
            );
        }

        let source_resistor_current = (source - line) / 50.0;
        let cable_resistor_current = (line - internal) / 0.12;
        let inductor_current = DC_SHORT_CONDUCTANCE * (internal - dangling);
        assert!(source_resistor_current.abs() <= 1.0e-9);
        assert!(cable_resistor_current.abs() <= 1.0e-9);
        assert!(inductor_current.abs() <= 1.0e-9);
        assert!((cable_resistor_current - inductor_current).abs() <= 1.0e-9);

        let source_branch = result
            .mna_branch_currents
            .iter()
            .find(|branch| branch.device_name.eq_ignore_ascii_case("V1"))
            .expect("source MNA branch is retained");
        assert!(source_branch.coefficients[0].norm() <= 1.0e-9);
        let inductor = result
            .reactive_spectra
            .iter()
            .find(|reactive| reactive.device_name.eq_ignore_ascii_case("Lcable"))
            .expect("inductor spectrum is retained");
        assert!(inductor.voltage_coefficients[0].norm() <= 1.0e-9);
        assert!(inductor.current_coefficients[0].norm() <= 1.0e-9);
    }

    #[test]
    fn periodic_cccs_missing_control_branch_fails_closed() {
        let mut circuit = CircuitData::new();
        let out = circuit.get_or_create_node("out");
        circuit.cccs.add("Fbad".to_string(), out, 0, 0, 2.0);
        let engine = Engine::new(SimulationConfig::default());
        let mut solver = HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), 1)
            .expect("solver fixture is valid");

        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("an unresolved CCCS control branch must not be stamped");
        let message = error.to_string();
        assert!(
            message.contains("Fbad")
                && message.contains("control")
                && message.contains("ordinal 0"),
            "unexpected missing-control diagnostic: {message}"
        );
    }

    #[test]
    fn periodic_ccvs_out_of_range_control_branch_fails_closed() {
        let mut circuit = CircuitData::new();
        let out = circuit.get_or_create_node("out");
        let branch = circuit.allocate_branch_named("Hbad");
        circuit
            .ccvs
            .add("Hbad".to_string(), out, 0, branch, branch + 1, 50.0);
        let engine = Engine::new(SimulationConfig::default());
        let mut solver = HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), 1)
            .expect("solver fixture is valid");

        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("an out-of-range CCVS control branch must not be stamped");
        let message = error.to_string();
        assert!(
            message.contains("Hbad")
                && message.contains("control")
                && message.contains("expected 1..=1"),
            "unexpected malformed-control diagnostic: {message}"
        );
    }

    #[test]
    fn periodic_multi_winding_transformer_preserves_mutual_sign_at_all_harmonics() {
        let mut circuit = CircuitData::new();
        let primary = circuit.get_or_create_node("primary");
        let secondary = circuit.get_or_create_node("secondary");
        let branch1 = circuit.allocate_branch_named("T1#1");
        let branch2 = circuit.allocate_branch_named("T1#2");
        let l1: Value = 100.0e-6;
        let l2: Value = 25.0e-6;
        let k: Value = -0.8;
        let mutual = k * (l1 * l2).sqrt();
        let mut transformer = MultiWindingTransformer::new(
            "T1".to_string(),
            vec![(primary, 0), (secondary, 0)],
            vec![l1, l2],
            vec![vec![1.0, k], vec![k, 1.0]],
        )
        .expect("valid transformer");
        transformer
            .set_branches(vec![
                circuit.get_branch_matrix_index(branch1),
                circuit.get_branch_matrix_index(branch2),
            ])
            .unwrap();
        circuit
            .multi_winding_transformers
            .push(MultiWindingTransformerBinding {
                branch_ordinals: vec![branch1, branch2],
                device: transformer,
            });

        let fundamental = 1.0e6;
        let harmonics = 3;
        let engine = Engine::new(SimulationConfig::default());
        let mut solver = HbSolver::try_new(
            HbConfig::new(fundamental).with_harmonics(harmonics),
            circuit.num_nodes(),
        )
        .expect("solver fixture is valid");
        engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect("multi-winding branch topology stamps");
        let load = 50.0;
        solver.add_conductance(secondary - 1, secondary - 1, 1.0 / load);
        for harmonic in 1..=harmonics {
            solver.set_harmonic_source(primary - 1, harmonic, 1.0, 0.0);
        }
        let mut state = HbSolverState::new(circuit.num_nodes(), harmonics);
        solver
            .solve_linear(&mut state)
            .expect("multi-winding exact HB solve completes");

        let leakage = l2 - mutual * mutual / l1;
        for harmonic in 1..=harmonics {
            let omega = 2.0 * std::f64::consts::PI * fundamental * harmonic as Value;
            let expected =
                Complex64::new(mutual / l1, 0.0) / Complex64::new(1.0, omega * leakage / load);
            let actual = state.x[secondary - 1][harmonic] / state.x[primary - 1][harmonic];
            let scale = expected.norm().max(1.0);
            assert!(
                (actual - expected).norm() <= 3.0e-10 * scale,
                "harmonic {harmonic}: actual={actual}, expected={expected}"
            );
        }
    }

    #[test]
    fn periodic_mutual_pair_missing_canonical_inductor_branch_fails_closed() {
        let mut circuit = CircuitData::new();
        let primary = circuit.get_or_create_node("primary");
        let secondary = circuit.get_or_create_node("secondary");
        let branch1 = circuit.allocate_branch_named("L1");
        let branch2 = circuit.allocate_branch_named("L2");
        circuit
            .inductors
            .add("L1".to_string(), primary, 0, branch1, 100.0e-6);
        circuit
            .inductors
            .add("L2".to_string(), secondary, 0, branch2, 25.0e-6);
        circuit.add_coupled_inductor_pair(
            branch1,
            branch2 + 1,
            CoupledInductorPair::new(
                "Kbad".to_string(),
                CoupledWinding {
                    node_pos: primary,
                    node_neg: 0,
                    inductance: 100.0e-6,
                },
                CoupledWinding {
                    node_pos: secondary,
                    node_neg: 0,
                    inductance: 25.0e-6,
                },
                0.8,
            ),
        );
        let engine = Engine::new(SimulationConfig::default());
        let mut solver =
            HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), circuit.num_nodes())
                .expect("solver fixture is valid");
        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("a mutual overlay with a missing branch must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("Kbad")
                && message.contains("missing second inductor")
                && message.contains("ordinal 3"),
            "unexpected malformed mutual topology diagnostic: {message}"
        );
    }

    #[test]
    fn periodic_authored_coupling_missing_resolved_overlay_fails_closed() {
        let mut circuit = CircuitData::new();
        let primary = circuit.get_or_create_node("primary");
        let secondary = circuit.get_or_create_node("secondary");
        let branch1 = circuit.allocate_branch_named("L1");
        let branch2 = circuit.allocate_branch_named("L2");
        circuit
            .inductors
            .add("L1".to_string(), primary, 0, branch1, 100.0e-6);
        circuit
            .inductors
            .add("L2".to_string(), secondary, 0, branch2, 25.0e-6);
        circuit.couplings.push(crate::device::InductorCoupling::new(
            "Kmissing".to_string(),
            vec!["L1".to_string(), "L2".to_string()],
            0.8,
        ));
        let engine = Engine::new(SimulationConfig::default());
        let mut solver =
            HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), circuit.num_nodes())
                .expect("solver fixture is valid");
        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("an unresolved authored K card must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("Kmissing")
                && message.contains("resolves to 0 runtime overlays")
                && message.contains("expected exactly one"),
            "unexpected unresolved coupling diagnostic: {message}"
        );
    }

    #[test]
    fn periodic_transformer_missing_device_branch_binding_fails_closed() {
        let mut circuit = CircuitData::new();
        let primary = circuit.get_or_create_node("primary");
        let secondary = circuit.get_or_create_node("secondary");
        let branch1 = circuit.allocate_branch_named("Tbad#1");
        let branch2 = circuit.allocate_branch_named("Tbad#2");
        let transformer = MultiWindingTransformer::new(
            "Tbad".to_string(),
            vec![(primary, 0), (secondary, 0)],
            vec![100.0e-6, 25.0e-6],
            vec![vec![1.0, 0.8], vec![0.8, 1.0]],
        )
        .expect("valid transformer");
        circuit
            .multi_winding_transformers
            .push(MultiWindingTransformerBinding {
                branch_ordinals: vec![branch1, branch2],
                device: transformer,
            });
        let engine = Engine::new(SimulationConfig::default());
        let mut solver =
            HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), circuit.num_nodes())
                .expect("solver fixture is valid");
        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("a transformer with missing device branch indices must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("Tbad")
                && message.contains("winding 1")
                && message.contains("canonical branch binding"),
            "unexpected transformer branch diagnostic: {message}"
        );
    }

    #[test]
    fn periodic_transmission_line_rejects_aliased_port_branches() {
        let mut circuit = CircuitData::new();
        let near = circuit.get_or_create_node("near");
        let far = circuit.get_or_create_node("far");
        let branch = circuit.allocate_branch_named("Tbad#ibr1");
        let mut line =
            crate::device::TransmissionLine::new("Tbad".to_string(), near, 0, far, 0, 50.0, 1.0e-9);
        line.set_zero_length_pass_through();
        line.set_zero_length_branch_ordinals(branch, branch);
        circuit.tlines.push(line);

        let engine = Engine::new(SimulationConfig::default());
        let mut solver =
            HbSolver::try_new(HbConfig::new(1.0e6).with_harmonics(1), circuit.num_nodes())
                .expect("solver fixture is valid");
        let error = engine
            .hb_stamp_periodic_mna_branches(&circuit, &mut solver)
            .expect_err("aliased transmission-line port branches must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("Tbad") && message.contains("aliases both ports"),
            "unexpected malformed transmission-line diagnostic: {message}"
        );
    }
}
