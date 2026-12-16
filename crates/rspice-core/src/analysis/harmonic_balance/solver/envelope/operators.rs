//! Keep the original harmonic transfer for the initial carrier. Slow-time
//! solves need the differential equation on an operator output instead:
//! an integral advances from the solved output even at zero frequency.

use super::*;
use crate::analysis::quasi_periodic::solve::{Circuit, LinearEntry, Sample};

pub(super) struct EnvelopeEquations<'a> {
    solver: &'a mut HbSolver,
    /// Private output row to input coordinate.
    integrals: std::collections::BTreeMap<usize, usize>,
}

impl<'a> EnvelopeEquations<'a> {
    pub(super) fn new(solver: &'a mut HbSolver) -> Self {
        #[cfg(feature = "veriloga")]
        let integrals = solver
            .exact_periodic_networks
            .iter()
            .filter_map(|network| match network {
                ExactPeriodicNetwork::VerilogAOperator {
                    input,
                    output,
                    transfer: HbOperatorTransfer::Integral | HbOperatorTransfer::MeanFreeIntegral,
                    ..
                } => Some((*output, *input)),
                _ => None,
            })
            .collect();
        #[cfg(not(feature = "veriloga"))]
        let integrals = Default::default();
        Self { solver, integrals }
    }
}

impl Circuit for EnvelopeEquations<'_> {
    fn unknowns(&self) -> usize {
        self.solver.unknowns()
    }
    fn voltage_equation(&self, row: usize) -> bool {
        self.solver.voltage_equation(row)
    }
    fn linear_entries(&self, frequency: Value) -> Result<Vec<LinearEntry>, Error> {
        let mut entries = self.solver.linear_entries(frequency)?;
        if !self.integrals.is_empty() {
            entries.retain(|(row, _, _)| !self.integrals.contains_key(row));
            let jw = Complex64::new(0., std::f64::consts::TAU * frequency);
            for (&output, &input) in &self.integrals {
                entries.push((output, output, jw));
                entries.push((output, input, Complex64::from(-1.0)));
            }
        }
        Ok(entries)
    }
    fn sample(&mut self, state: &[Value], jacobian: bool) -> Result<Sample, Error> {
        self.sample_at_phases(state, &[], jacobian)
    }
    fn sample_at_phases(
        &mut self,
        state: &[Value],
        phases: &[Value],
        jacobian: bool,
    ) -> Result<Sample, Error> {
        let mut sample = self.solver.sample_at_phases(state, phases, jacobian)?;
        // Only the private output row receives the initial condition. All
        // physical uses of the operator, and its input equation, remain.
        if !self.integrals.is_empty() {
            sample
                .current
                .retain(|(row, _)| !self.integrals.contains_key(row));
            sample
                .conductance
                .retain(|(row, _, _)| !self.integrals.contains_key(row));
        }
        Ok(sample)
    }
}
