//! Public nonlinear-device registration helpers for the HB solver.

use super::*;
#[cfg(feature = "veriloga")]
use crate::analysis::harmonic_balance::HbForcingStep;
impl HbSolver {
    /// Add a nonlinear device for Newton iteration
    pub fn add_nonlinear_device(&mut self, device: NonlinearDeviceInstance) {
        let fallback_name = format!("{:?}#{}", device.device_type, self.nonlinear_devices.len());
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            fallback_name,
            HbNonlinearDevice {
                device,
                switch_branch: None,
                resolved_diode_junction: None,
            },
            NonlinearNoiseTemperature::Ambient,
        );
    }

    /// Keep the complete terminal law even when the carrier solve holds
    /// the switch's hysteresis in one state.
    pub(crate) fn add_named_voltage_switch(
        &mut self,
        name: impl Into<String>,
        device: NonlinearDeviceInstance,
        branch: crate::device::VoltageSwitchBranch,
    ) {
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            name,
            HbNonlinearDevice {
                device,
                switch_branch: Some(Box::new(branch)),
                resolved_diode_junction: None,
            },
            NonlinearNoiseTemperature::Ambient,
        );
    }

    /// Register an engine-resolved nonlinear device under its authored name.
    #[cfg(test)]
    pub(crate) fn add_named_nonlinear_device(
        &mut self,
        name: impl Into<String>,
        device: NonlinearDeviceInstance,
    ) {
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            name,
            HbNonlinearDevice {
                device,
                switch_branch: None,
                resolved_diode_junction: None,
            },
            NonlinearNoiseTemperature::Ambient,
        );
    }

    /// Register an engine-resolved Level-1 diode without changing the public
    /// direct-solver device representation.
    pub(crate) fn add_named_resolved_diode(
        &mut self,
        name: impl Into<String>,
        device: NonlinearDeviceInstance,
        junction: crate::device::semiconductor::ResolvedDiodeJunction,
        noiseless: bool,
    ) {
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            name,
            HbNonlinearDevice {
                device,
                switch_branch: None,
                resolved_diode_junction: Some(junction),
            },
            if noiseless {
                NonlinearNoiseTemperature::Disabled
            } else {
                NonlinearNoiseTemperature::Ambient
            },
        );
    }

    /// Add an engine-resolved nonlinear device while retaining its
    /// instance-specific thermal-noise temperature offset.
    pub(crate) fn add_named_nonlinear_device_with_noise_temperature_offset(
        &mut self,
        name: impl Into<String>,
        device: NonlinearDeviceInstance,
        noise_temperature_offset: Value,
    ) {
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            name,
            HbNonlinearDevice {
                device,
                switch_branch: None,
                resolved_diode_junction: None,
            },
            NonlinearNoiseTemperature::Offset(noise_temperature_offset),
        );
    }

    /// Add an engine-resolved nonlinear device with an absolute instance TEMP.
    pub(crate) fn add_named_nonlinear_device_with_absolute_noise_temperature(
        &mut self,
        name: impl Into<String>,
        device: NonlinearDeviceInstance,
        noise_temperature: Value,
    ) {
        self.add_wrapped_nonlinear_device_with_noise_temperature(
            name,
            HbNonlinearDevice {
                device,
                switch_branch: None,
                resolved_diode_junction: None,
            },
            NonlinearNoiseTemperature::Absolute(noise_temperature),
        );
    }

    fn add_wrapped_nonlinear_device_with_noise_temperature(
        &mut self,
        name: impl Into<String>,
        device: HbNonlinearDevice,
        noise_temperature: NonlinearNoiseTemperature,
    ) {
        self.kept_small_signal_spectra = None;
        self.nonlinear_devices.push(device);
        self.nonlinear_device_names.push(name.into());
        self.nonlinear_noise_temperatures.push(noise_temperature);
    }

    /// Disabling a source leaves the carrier and its physical Jacobian intact.
    pub(crate) fn disable_nonlinear_noise_where(&mut self, quiet: impl Fn(&str) -> bool) {
        for (name, noise) in self
            .nonlinear_device_names
            .iter()
            .zip(&mut self.nonlinear_noise_temperatures)
        {
            if quiet(name) {
                *noise = NonlinearNoiseTemperature::Disabled;
            }
        }
    }

    /// Add a diode for Newton iteration
    #[cfg(test)]
    pub fn add_diode(&mut self, anode: usize, cathode: usize, is: Value, n: Value) {
        self.add_nonlinear_device(NonlinearDeviceInstance::diode(anode, cathode, is, n));
    }

    /// Add a Verilog-A instance to the F/Q sampler. Its residual must be
    /// `F(x) + dQ(x)/dt`, which the harmonic-balance capability gate decides
    /// before the solver is built.
    #[cfg(feature = "veriloga")]
    pub(crate) fn try_add_veriloga_device(
        &mut self,
        device: crate::device::veriloga::VerilogADevice,
    ) -> Result<(), HbError> {
        self.try_add_forced_veriloga_device(device, Vec::new())
    }

    /// Integrate each held current over its actual interval. A rectangular
    /// pulse's Fourier coefficients therefore do not depend on the FFT grid
    /// or on whether a collocation point lands exactly on an HDL edge.
    #[cfg(feature = "veriloga")]
    fn stamp_held_sources(&mut self, steps: &[HbForcingStep]) {
        for (index, step) in steps.iter().enumerate() {
            let end = steps.get(index + 1).map_or(1.0, |next| next.phase);
            let duty = end - step.phase;
            for &(row, current, charge) in &step.rhs {
                self.add_dc_source(row, current * duty);
                if duty == 1.0 || (current == 0.0 && charge == 0.0) {
                    continue;
                }
                for harmonic in 1..=self.config.num_harmonics {
                    let k = harmonic as f64 * std::f64::consts::PI;
                    let amplitude = 2.0 * (k * duty).sin() / k;
                    let phase = -k * (step.phase + end);
                    if current != 0.0 {
                        self.add_harmonic_source(row, harmonic, current * amplitude, phase);
                    }
                    if charge != 0.0 {
                        // The derivative contributes jωQ, including the seam
                        // impulse, and no DC term.
                        let omega = 2.0 * k * self.config.fundamental_freq;
                        self.add_harmonic_source(
                            row,
                            harmonic,
                            charge * omega * amplitude,
                            phase + std::f64::consts::FRAC_PI_2,
                        );
                    }
                }
            }
        }
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn try_add_forced_veriloga_device(
        &mut self,
        device: crate::device::veriloga::VerilogADevice,
        mut forcing: Vec<HbForcingStep>,
    ) -> Result<(), HbError> {
        // Converter currents are wholly independent of the analog solution.
        self.stamp_held_sources(&forcing);
        for step in &mut forcing {
            step.rhs.clear();
        }
        if forcing.first().is_some_and(|step| step.controls.is_empty()) {
            forcing.clear();
        }
        // Branch currents and mathematical states are unknowns, not node
        // voltages: no shunt conductance may enter their equations.
        for node in device.non_electrical_node_indices() {
            if node > self.num_nodes {
                return Err(HbError::InvalidCircuit(format!(
                    "Verilog-A device '{}' has unregistered periodic unknowns",
                    device.name
                )));
            }
            if let Err(index) = self.non_electrical_nodes.binary_search(&(node - 1)) {
                self.non_electrical_nodes.insert(index, node - 1);
            }
        }
        // Each operator site with state carries its input and its output as
        // unknowns of its own; a network ties them at every harmonic.
        let mut ports = Vec::new();
        for site in device.periodic_operator_sites() {
            let mut rows = [0; 2];
            for (row, role) in rows.iter_mut().zip(["input", "output"]) {
                let branch_ordinal = self.exact_mna_branches().len() + 1;
                *row = self.num_nodes + self.exact_mna_branches().len();
                self.try_push_periodic_mna_branch(
                    ExactMnaBranch::AuxiliaryState {
                        branch_ordinal,
                        canonical: false,
                    },
                    &super::runtime_site_row_name(&device.name, site, role),
                )?;
            }
            ports.push((rows[0], rows[1]));
        }
        let unknowns = self.num_nodes + self.exact_mna_branches().len();
        let (device, networks) = HbVerilogADevice::try_new(
            device,
            self.config.fundamental_freq,
            unknowns,
            &ports,
            forcing,
        )?;
        self.stamp_held_sources(device.forcing());
        self.kept_small_signal_spectra = None;
        self.veriloga_nonlinear_devices.push(device);
        for network in networks {
            self.try_add_exact_periodic_network(ExactPeriodicNetwork::VerilogAOperator {
                name: network.name,
                input: network.input,
                output: network.output,
                transfer: network.transfer,
            })?;
        }
        Ok(())
    }

    /// The outputs of the operator sites runtime instance `instance` has the
    /// solver carry as unknowns of its own, over the orbit it solved, in the
    /// order of
    /// [`rspice_veriloga::device::VerilogADevice::periodic_operator_sites`];
    /// `None` when the solver does not sample the instance.
    #[cfg(feature = "veriloga")]
    pub(crate) fn runtime_orbit_outputs(
        &self,
        instance: &str,
    ) -> Option<Vec<super::RuntimeOrbitOutput>> {
        self.veriloga_nonlinear_devices
            .iter()
            .find(|device| device.name() == instance)
            .map(|device| device.orbit_outputs().collect())
    }

    /// The row of each operator site of generated instance `instance` that
    /// the solver carries as an unknown of its own, its output's, in the
    /// model's site order; `None` when the solver does not sample the
    /// instance.
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn generated_carried_output_rows(&self, instance: &str) -> Option<Vec<usize>> {
        self.generated_nonlinear_devices
            .iter()
            .find(|device| device.name() == instance)
            .map(|device| device.carried_output_rows().collect())
    }

    /// Generated instance `instance` as the solver samples it: a copy whose
    /// analysis's initial step was evaluated and accepted when the sampler
    /// was built, so a variable the generator proved set only there holds the
    /// value every sample reads; `None` when the solver does not sample the
    /// instance.
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn generated_sampled_instance(
        &self,
        instance: &str,
    ) -> Option<&crate::device::veriloga_builtins::BuiltinVerilogAInstance> {
        self.generated_nonlinear_devices
            .iter()
            .find(|device| device.name() == instance)
            .map(|device| device.sampled_instance())
    }

    /// Add a generated compact model to the F/Q sampler. The generator must
    /// have proved its residual `F(x) + dQ(x)/dt`, which the harmonic-balance
    /// capability gate checks before the solver is built. `lattice_hz` is the
    /// highest line of the quasi-periodic lattice being solved, or `None` in
    /// harmonic balance: the charge probe steps over `1/ω` of that line (of
    /// the HB fundamental without one, as for a lattice of DC alone), and a
    /// quasi-periodic solve gets `F` as its companion's terms.
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) fn try_add_generated_veriloga_device(
        &mut self,
        device: crate::device::veriloga_builtins::BuiltinVerilogAInstance,
        simparams: rspice_veriloga_runtime::GeneratedSimulationParameters,
        lattice_hz: Option<Value>,
    ) -> Result<(), HbError> {
        // Each carried operator site's input and output are unknowns of
        // their own; a network ties them at every harmonic.
        let mut ports = Vec::new();
        for (index, kind) in device.harmonic_balance_periodic_sites().iter().enumerate() {
            let mut rows = [0; 2];
            for (row, role) in rows.iter_mut().zip(["input", "output"]) {
                let branch_ordinal = self.exact_mna_branches().len() + 1;
                *row = self.num_nodes + self.exact_mna_branches().len();
                self.try_push_periodic_mna_branch(
                    ExactMnaBranch::AuxiliaryState {
                        branch_ordinal,
                        canonical: false,
                    },
                    &super::generated_site_row_name(&device.instance_name, *kind, index, role),
                )?;
            }
            ports.push((rows[0], rows[1]));
        }
        let name = device.instance_name.clone();
        let unknowns = self.num_nodes + self.exact_mna_branches().len();
        let (device, transfers) = HbGeneratedDevice::try_new(
            device,
            lattice_hz
                .filter(|&hz| hz > 0.0)
                .unwrap_or(self.config.fundamental_freq),
            lattice_hz.is_some(),
            self.num_nodes,
            unknowns,
            simparams,
            &ports,
        )?;
        for (index, (input, output, transfer)) in transfers.into_iter().enumerate() {
            self.try_add_exact_periodic_network(ExactPeriodicNetwork::VerilogAOperator {
                name: format!("{name}:operator{index}"),
                input,
                output,
                transfer,
            })?;
        }
        let num_nodes = self.num_nodes;
        self.generated_step_nodes.extend(
            device
                .stamped_rows()
                .iter()
                .copied()
                .filter(|&row| row < num_nodes),
        );
        self.generated_step_nodes.sort_unstable();
        self.generated_step_nodes.dedup();
        self.kept_small_signal_spectra = None;
        self.generated_nonlinear_devices.push(device);
        Ok(())
    }

    /// Check if circuit has nonlinear devices
    pub fn has_nonlinear_devices(&self) -> bool {
        !self.nonlinear_devices.is_empty() || self.has_native_periodic_devices()
    }

    // =========================================================================
    // DC Operating Point Solver
    // =========================================================================
    //
    // Solves the DC component (harmonic 0) before full HB iteration.
    // This establishes nonlinear device operating points and provides a
    // much better initial guess for the HB Newton iteration.
    //
    // Flow: DC Solve → Initialize Harmonics → Full HB Newton
    // =========================================================================
}
