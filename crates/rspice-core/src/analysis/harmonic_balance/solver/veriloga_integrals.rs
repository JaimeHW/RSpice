//! Post-solve mean checks for Verilog-A integral inputs.
//!
//! An integral can have a periodic output only if the input has zero
//! mean, and an `idtmod`'s phase repeats only if its input's mean is the
//! rate of its whole turns. The input is an augmented MNA coordinate in both
//! representations.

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

    /// The refusal for an `idtmod` phase whose input's mean is off the rate
    /// of its whole turns: what its integral gains over the period, the mean
    /// times the period, misses those turns by more than `reltol` of the
    /// integral's peak over the period plus the absolute tolerance, the test
    /// the transient applies to the integral. `None` when every phase closes.
    #[cfg(feature = "veriloga")]
    pub(super) fn wrapped_turns_refusal(&mut self, state: &HbSolverState) -> Option<HbError> {
        let phases: Vec<_> = self
            .veriloga_nonlinear_devices
            .iter()
            .flat_map(super::HbVerilogADevice::wrapped_phases)
            .collect();
        let period = self.config.fundamental_freq.recip();
        let nodes = self.num_nodes;
        for phase in phases {
            let mean = state
                .mna_branch_currents
                .get(phase.input - nodes)?
                .first()?
                .re;
            let output = self
                .fft
                .to_time_domain(state.mna_branch_currents.get(phase.output - nodes)?);
            let count = output.len();
            let start = *output.first()?;
            let peak = output
                .iter()
                .enumerate()
                .map(|(sample, value)| {
                    phase
                        .rate
                        .mul_add(period * sample as Value / count as Value, *value)
                        .abs()
                })
                .fold(phase.rate.mul_add(period, start).abs(), Value::max);
            let closure = (mean - phase.rate).abs() * period;
            if closure > self.config.tolerance * peak + self.voltage_abstol {
                let turns = mean * period / phase.modulus;
                // Enough decimals that a count a hair off a whole number
                // does not print as one.
                let count = (1..=9)
                    .map(|decimals| format!("{turns:.decimals$}"))
                    .find(|text| {
                        text.parse::<Value>()
                            .is_ok_and(|value| value.fract() != 0.0)
                    })
                    .unwrap_or_else(|| format!("{turns}"));
                return Some(HbError::InvalidCircuit(format!(
                    "idtmod in '{}' turns {count} times in one period of the {} fundamental, so \
                     its phase cannot repeat at that fundamental. Choose a fundamental whose \
                     period holds a whole number of its turns.",
                    phase.instance,
                    hertz(self.config.fundamental_freq)
                )));
            }
        }
        None
    }
}

/// A frequency as a message writes it: `100 kHz`.
#[cfg(feature = "veriloga")]
fn hertz(value: Value) -> String {
    const PREFIXES: [(Value, &str); 5] =
        [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k"), (1.0, "")];
    let (scale, prefix) = PREFIXES
        .into_iter()
        .find(|(scale, _)| value.abs() >= *scale * (1.0 - 1e-12))
        .unwrap_or((1.0, ""));
    let digits = format!("{:.6}", value / scale);
    let digits = digits.trim_end_matches('0').trim_end_matches('.');
    format!("{digits} {prefix}Hz")
}
