//! Generated Verilog-A state at the origin of an HB envelope continuation.
//!
//! This is the one place the continuation produces a generated model's
//! accepted `ddt` and `idt` histories from the carrier. A generated model
//! keeps its integration history per `ddt` operand, so each charge is taken
//! from the model's own evaluation at the carrier's phase zero, as the
//! operating point that starts a transient takes it, and the transient that
//! continues from the origin restarts its integration at order one from
//! there.
use super::*;

impl Engine {
    /// Whether the circuit holds a generated Verilog-A instance.
    pub(super) fn hb_has_generated_devices(circuit: &CircuitData) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            circuit.has_generated_veriloga_devices()
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            let _ = circuit;
            false
        }
    }

    /// The rows harmonic balance appends for the generated models' carried
    /// operator sites, after every other auxiliary row: each instance's
    /// sites in order, each site's input row and then its output row.
    pub(super) fn hb_generated_site_row_names(circuit: &CircuitData) -> Vec<String> {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            use crate::analysis::harmonic_balance::generated_site_row_name;
            circuit
                .generated_veriloga_devices()
                .iter()
                .flat_map(|device| {
                    device
                        .harmonic_balance_periodic_sites()
                        .iter()
                        .enumerate()
                        .flat_map(move |(site, &kind)| {
                            ["input", "output"].map(|role| {
                                generated_site_row_name(&device.instance_name, kind, site, role)
                            })
                        })
                })
                .collect()
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            let _ = circuit;
            Vec::new()
        }
    }

    /// Start every generated model's accepted state at the continuation's
    /// origin `solution`, the carrier at phase zero: a fresh transient
    /// trajectory whose operating-point step is evaluated there, so each
    /// `ddt` holds its charge there with no companion current, each limiter
    /// is anchored there and each value a model sets in `@(initial_step)`
    /// holds; each carried `idt` holds `row_at` of its output row as its
    /// accepted value, with the integrand it sees there as its previous input.
    /// The envelope capability refuses a model that carries both a `ddt` and
    /// an `idt`, whose `ddt` charge this hold would not seed.
    pub(super) fn hb_seed_generated_continuation(
        circuit: &mut CircuitData,
        solution: &[Value],
        row_at: impl Fn(&str) -> Option<Value>,
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            use crate::analysis::harmonic_balance::generated_site_row_name;
            if circuit.generated_veriloga_devices().is_empty() {
                return Ok(());
            }
            circuit
                .begin_veriloga_analysis_in_phase(
                    2,
                    rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
                )
                .map_err(SimulationError::Circuit)?;
            let mut held = Vec::new();
            for (index, device) in circuit
                .generated_veriloga_devices_mut()
                .iter_mut()
                .enumerate()
            {
                let sites = device.harmonic_balance_periodic_sites();
                let first = sites.len() - device.periodic_integral_count();
                let integrals = sites
                    .iter()
                    .enumerate()
                    .skip(first)
                    .map(|(site, &kind)| {
                        let name =
                            generated_site_row_name(&device.instance_name, kind, site, "output");
                        row_at(&name).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "HB Envelope phase projection omitted generated operator row \
                                 '{name}'"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if !integrals.is_empty() {
                    device.hold_integrals(&integrals, None);
                    held.push((index, integrals));
                }
            }
            let seeded = circuit
                .seed_generated_veriloga_bias(solution)
                .map_err(SimulationError::Circuit);
            let devices = circuit.generated_veriloga_devices_mut();
            let mut started = Ok(());
            for (index, integrals) in held {
                let device = devices
                    .iter_mut()
                    .nth(index)
                    .expect("a held instance is one of the circuit's");
                if seeded.is_ok() && started.is_ok() {
                    started = device
                        .start_held_integrals(&integrals)
                        .map_err(SimulationError::Circuit);
                } else {
                    device.release_held_integrals();
                }
            }
            seeded.and(started)
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            let _ = (circuit, solution, row_at);
            Ok(())
        }
    }
}
