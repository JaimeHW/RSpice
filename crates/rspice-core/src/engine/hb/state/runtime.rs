//! Runtime Verilog-A state at phase zero of a harmonic-balance carrier.
use super::*;

impl Engine {
    pub(super) fn hb_has_runtime_devices(circuit: &CircuitData) -> bool {
        #[cfg(feature = "veriloga")]
        {
            !circuit.veriloga_devices().is_empty()
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = circuit;
            false
        }
    }

    pub(super) fn hb_runtime_site_row_names(circuit: &CircuitData) -> Vec<String> {
        #[cfg(feature = "veriloga")]
        {
            use crate::analysis::harmonic_balance::runtime_site_row_name;
            circuit
                .veriloga_devices()
                .iter()
                .flat_map(|device| {
                    device
                        .periodic_operator_sites()
                        .into_iter()
                        .flat_map(move |site| {
                            ["input", "output"]
                                .map(|role| runtime_site_row_name(&device.name, site, role))
                        })
                })
                .collect()
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = circuit;
            Vec::new()
        }
    }

    pub(super) fn hb_seed_runtime_continuation(
        circuit: &mut CircuitData,
        solution: &[Value],
        row_at: impl Fn(&str) -> Option<Value>,
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        {
            use crate::analysis::harmonic_balance::runtime_site_row_name;
            if !Self::hb_has_runtime_devices(circuit) {
                return Ok(());
            }
            // Starting generated devices also initializes every runtime
            // instance. Never begin the analysis twice on a shared circuit.
            if !Self::hb_has_generated_devices(circuit) {
                circuit
                    .begin_veriloga_analysis_in_phase(
                        2,
                        rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
                    )
                    .map_err(SimulationError::Circuit)?;
            }
            circuit
                .prepare_veriloga_timepoint(
                    0.,
                    0.,
                    &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                    false,
                    false,
                )
                .map_err(SimulationError::Circuit)?;
            for device in circuit.veriloga_devices_mut().iter_mut() {
                let outputs = device
                    .periodic_operator_sites()
                    .into_iter()
                    .map(|site| {
                        let name = runtime_site_row_name(&device.name, site, "output");
                        row_at(&name).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "HB Envelope phase projection omitted runtime operator row '{name}'"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                device
                    .try_seed_periodic_origin(solution, &outputs)
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "HB Envelope could not restart Verilog-A device '{}': {error}",
                            device.name
                        ))
                    })?;
            }
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (circuit, solution, row_at);
        Ok(())
    }
}
