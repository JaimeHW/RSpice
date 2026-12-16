//! Post-solve mean checks for Verilog-A integral inputs.
//!
//! An integral can have a periodic output only if the input has zero
//! mean. The input is an augmented MNA coordinate in both representations.

use super::{Complex64, HbError, HbSolver, HbSolverState, Value};

pub(super) enum Orbit<'a> {
    Periodic(&'a HbSolverState),
    QuasiPeriodic {
        spectra: &'a [Vec<Complex64>],
        dc: usize,
    },
}

impl HbSolver {
    pub(super) fn check_veriloga_integrals(
        &self,
        orbit: Orbit<'_>,
        reltol: Value,
        abstol: Value,
    ) -> Result<(), HbError> {
        let (spectra, offset, dc, peak, analysis, span, steady) = match orbit {
            Orbit::Periodic(state) => (
                state.mna_branch_currents.as_slice(),
                self.num_nodes,
                0,
                1.0,
                "harmonic balance",
                "period",
                "periodic",
            ),
            // Each frequency has a positive and a negative line. Double
            // either coefficient to recover the one-sided peak used by HB.
            Orbit::QuasiPeriodic { spectra, dc } => (
                spectra,
                0,
                dc,
                2.0,
                "quasi-periodic analysis",
                "orbit",
                "quasi-periodic",
            ),
        };
        let check = |input: usize, site: &dyn Fn() -> String| {
            let Some(spectrum) = input
                .checked_sub(offset)
                .and_then(|i| spectra.get(i))
                .filter(|values| dc < values.len())
            else {
                return Err(HbError::InvalidCircuit(format!(
                    "{analysis} lost the input spectrum of {}",
                    site()
                )));
            };
            let scale = spectrum
                .iter()
                .enumerate()
                .filter(|&(line, _)| line != dc)
                .map(|(_, value)| peak * value.norm())
                .fold(0.0, Value::max);
            let mean = spectrum[dc];
            if mean.norm() > reltol * scale + abstol {
                return Err(HbError::InvalidCircuit(format!(
                    "{analysis} cannot carry {}: its input has mean {:e} over the {span}, so its output ramps and has no {steady} steady state",
                    site(),
                    mean.re
                )));
            }
            Ok(())
        };
        #[cfg(feature = "veriloga")]
        for device in &self.veriloga_nonlinear_devices {
            for (row, label) in device.integral_inputs() {
                check(row, &|| {
                    format!("{label} of Verilog-A device '{}'", device.name())
                })?;
            }
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in &self.generated_nonlinear_devices {
            for (row, site) in device.integral_inputs() {
                check(row, &|| {
                    format!(
                        "`idt` site {site} of generated Verilog-A device '{}'",
                        device.name()
                    )
                })?;
            }
        }
        Ok(())
    }
}
