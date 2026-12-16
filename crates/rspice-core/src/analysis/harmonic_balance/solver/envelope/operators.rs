//! Keep the original harmonic transfer for the initial carrier. Slow-time
//! solves need the differential equation on an operator output instead:
//! an integral advances from the solved output even at zero frequency.

use super::*;
use crate::analysis::quasi_periodic::solve::{Circuit, LinearEntry, Sample};

/// A first-order equation (s-a)(y-d*u) = bc*u with s=jω+d/dτ.
/// The output row stores the observable state y-d*u, so feedthrough
/// contributes no spurious slow-time derivative. Integrals have a=d=0.
pub(super) struct OutputRow {
    input: usize,
    a: Value,
    bc: Value,
    d: Value,
}
pub(super) type OutputRows = std::collections::BTreeMap<usize, OutputRow>;

pub(super) struct EnvelopeEquations<'a> {
    pub(super) solver: &'a mut HbSolver,
    pub(super) rows: OutputRows,
}

pub(super) fn add_network(
    network: &ExactPeriodicNetwork,
    storage: &mut Vec<JacobianEntry>,
    rows: &mut OutputRows,
) -> Result<(), Error> {
    #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
    let _ = storage;
    // Generated models carry derivatives in storage. Only runtime integrals
    // and Laplace filters replace output equations in the slow-time solve.
    #[cfg(not(feature = "veriloga"))]
    let _ = rows;
    match network {
        // A carried derivative y-su=0 stores -u on its output row.
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        ExactPeriodicNetwork::VerilogAOperator {
            input,
            output,
            transfer: HbOperatorTransfer::Derivative,
            ..
        } => {
            storage.push((*output, *input, -1.));
            Ok(())
        }
        #[cfg(feature = "veriloga")]
        ExactPeriodicNetwork::VerilogAOperator {
            input,
            output,
            transfer: HbOperatorTransfer::Integral | HbOperatorTransfer::MeanFreeIntegral,
            ..
        } => {
            storage.push((*output, *output, 1.));
            rows.insert(
                *output,
                OutputRow {
                    input: *input,
                    a: 0.,
                    bc: 1.,
                    d: 0.,
                },
            );
            Ok(())
        }
        #[cfg(feature = "veriloga")]
        ExactPeriodicNetwork::VerilogAOperator {
            name,
            input,
            output,
            transfer: HbOperatorTransfer::Laplace(filter),
            ..
        } => {
            let model = filter.realization().map_err(|e| {
                Error::InvalidCircuit(format!("invalid Envelope filter '{name}': {e}"))
            })?;
            if model.a.is_empty() {
                return Ok(());
            }
            if model.a.len() != 1 {
                return Err(Error::InvalidCircuit(format!(
                    "multirate Envelope requires at most one state for filter '{name}'"
                )));
            }
            let bc = model.b[0] * model.c[0];
            if !bc.is_finite() {
                return Err(Error::InvalidCircuit(format!(
                    "multirate Envelope coefficient overflow for filter '{name}'"
                )));
            }
            storage.push((*output, *output, 1.));
            if model.d != 0. {
                storage.push((*output, *input, -model.d));
            }
            rows.insert(
                *output,
                OutputRow {
                    input: *input,
                    a: model.a[0][0],
                    bc,
                    d: model.d,
                },
            );
            Ok(())
        }
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        ExactPeriodicNetwork::VerilogAOperator { name, .. } => Err(Error::InvalidCircuit(format!(
            "multirate Envelope does not carry the slow-time state of operator '{name}'"
        ))),
        _ => Err(Error::InvalidCircuit(
            "multirate Envelope requires explicit distributed-network memory states".into(),
        )),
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
        if !self.rows.is_empty() {
            entries.retain(|(row, _, _)| !self.rows.contains_key(row));
            let jw = Complex64::new(0., std::f64::consts::TAU * frequency);
            for (&output, row) in &self.rows {
                let pole = jw - row.a;
                entries.push((output, output, pole));
                entries.push((output, row.input, -row.d * pole - row.bc));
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
        if !self.rows.is_empty() {
            sample
                .current
                .retain(|(row, _)| !self.rows.contains_key(row));
            sample
                .conductance
                .retain(|(row, _, _)| !self.rows.contains_key(row));
        }
        Ok(sample)
    }
}
