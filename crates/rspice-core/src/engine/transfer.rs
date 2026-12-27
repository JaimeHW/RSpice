//! DC small-signal transfer-function analysis (`.TF`).
//!
//! Computes the three quantities ngspice reports for `.TF output insrc`:
//! the transfer function (gain), the input impedance seen by the input
//! source, and the output impedance at the probe. All three come from
//! linear solves of the DC-linearized circuit at 0 Hz:
//!
//! 1. Drive the input source with a unit AC excitation (all other AC
//!    excitations cleared): the probe value is the gain, and the input
//!    source's own branch voltage/current gives the input impedance.
//! 2. Drive the probe with a unit AC current (input source's AC cleared):
//!    the probe voltage is the output impedance.

use super::ac::{AcExcitation, PreparedAc};
use super::{Engine, SimulationError};
use crate::abort_signal::AbortSignal;
use crate::analysis::ac::AcResult;
use crate::analysis::{
    SourceTransfer, SweptTransferResult, TransferFunctionResult, TransferSourceQuantity,
};
use crate::solver::ComplexMatrix;
use crate::{CircuitData, Complex64};
use crate::{Netlist, Value};

/// ngspice's sentinel for an effectively infinite impedance (tfanal.c
/// clamps nonpositive branch-probe conductance to 1e-20).
const NGSPICE_INFINITE_IMPEDANCE: Value = 1.0e20;

impl Engine {
    /// A composite terminal's response includes its shunt paths. A series
    /// meter provides one physical row for the swept response, including
    /// its frequency dependence.
    fn transfer_circuit(
        &self,
        netlist: &Netlist,
        current_output: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        self.build_circuit_for_analysis(
            netlist,
            &[],
            None,
            None,
            current_output.map(super::builder::BranchRequest::TerminalCurrent),
            abort,
        )
        .map(|built| built.circuit)
    }

    /// Run `.TF` transfer-function analysis, cancellable through `abort`.
    pub fn run_transfer_function_with_abort(
        &self,
        netlist: &Netlist,
        output_node: &str,
        reference_node: Option<&str>,
        output_is_current: bool,
        input_source: &str,
        abort: &dyn AbortSignal,
    ) -> Result<TransferFunctionResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let output_node = if output_is_current {
            output_node
        } else {
            netlist.ground_policy().canonical_node(output_node)
        };
        let reference_node =
            reference_node.map(|node| netlist.ground_policy().canonical_node(node));
        // A DC transfer can adopt a transient's state. Preserve its layout
        // and use the same lead projection as ordinary AC at zero frequency.
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        let voltage_input = circuit
            .voltage_sources
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(input_source))
            .filter(|&index| !circuit.voltage_source_is_meter(index));
        let current_input = circuit
            .current_sources
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(input_source));
        let excitation = if voltage_input.is_some() {
            AcExcitation::for_port(&circuit, input_source)?
        } else if let Some(index) = current_input {
            AcExcitation::current_probe(
                &circuit,
                circuit.current_sources.node_neg[index],
                circuit.current_sources.node_pos[index],
            )?
        } else {
            return Err(SimulationError::Netlist(format!(
                ".TF input `{input_source}` is not an independent V/I source in the elaborated circuit"
            )));
        };
        let node_id = |name: &str| {
            let name = netlist.ground_policy().canonical_node(name);
            circuit.get_node_by_name(name).ok_or_else(|| {
                SimulationError::Netlist(format!(".TF references unknown node `{name}`"))
            })
        };
        let (output_probe, direct) = if output_is_current {
            AcExcitation::dc_terminal_probe(&circuit, output_node)?
        } else {
            (
                AcExcitation::current_probe(
                    &circuit,
                    node_id(output_node)?,
                    node_id(reference_node.unwrap_or("0"))?,
                )?,
                0.,
            )
        };
        // One elaboration and bias state, with independent right-hand sides.
        // Authored excitations at every hierarchy level are excluded, and no
        // synthetic source name can collide with an authored element.
        let PreparedAc {
            mut circuit,
            mut matrix,
            linearization,
            excitation,
        } = engine.prepare_ac_circuit_with_excitation(
            netlist,
            circuit,
            Some(excitation),
            super::CapabilityAnalysis::Tf,
            None,
            abort,
        )?;
        engine.ensure_result_shape(1, 3)?;
        circuit.keep_gshunt_in_dc_linearization();
        let mut workspace = ComplexMatrix::from_real_structure(&matrix);
        let solve = |circuit: &mut CircuitData, final_step| {
            linearization.prepare_frequency(circuit, &mut workspace, 0.0, final_step, abort)?;
            let solution = if circuit.matrix_size() == 0 {
                Vec::new()
            } else {
                linearization.solve(&mut workspace, &excitation, abort)?
            };
            let drive = ac_result(circuit, solution);
            abort.observe_progress(0.5);
            let gain = if output_is_current {
                branch_current(&drive, output_node).ok_or_else(|| {
                    SimulationError::Netlist(format!(
                        ".TF output `{output_node}` has no branch current"
                    ))
                })?
            } else {
                voltage_difference(&drive, output_node, reference_node)?
            };
            let input_impedance = if voltage_input.is_some() {
                let current = branch_current(&drive, input_source).ok_or_else(|| {
                    SimulationError::Netlist(format!(
                        ".TF input `{input_source}` has no branch current"
                    ))
                })?;
                if current == 0.0 {
                    Value::INFINITY
                } else {
                    -1.0 / current
                }
            } else {
                let index = current_input.expect("validated independent current source");
                let value = |node: usize| {
                    if node == 0 {
                        0.0
                    } else {
                        drive.voltages[node - 1].re
                    }
                };
                value(circuit.current_sources.node_neg[index])
                    - value(circuit.current_sources.node_pos[index])
            };
            let output_impedance =
                if output_is_current && output_node.eq_ignore_ascii_case(input_source) {
                    // ngspice reuses Zin when the input and current probe are the
                    // same source, before applying its general branch sentinel.
                    input_impedance
                } else {
                    let solution = if circuit.matrix_size() == 0 {
                        Vec::new()
                    } else {
                        linearization.solve(&mut workspace, &output_probe, abort)?
                    };
                    let output = ac_result(circuit, solution);
                    if output_is_current {
                        let current = branch_current(&output, output_node).ok_or_else(|| {
                            SimulationError::Netlist(format!(
                                ".TF output `{output_node}` has no branch current"
                            ))
                        })?;
                        1.0 / (current + direct).max(1.0 / NGSPICE_INFINITE_IMPEDANCE)
                    } else {
                        voltage_difference(&output, output_node, reference_node)?
                    }
                };
            Ok((gain, input_impedance, output_impedance))
        };
        let (gain, input_impedance, output_impedance) = Self::solve_accepted_frequency_point(
            &mut circuit,
            &mut matrix,
            &linearization.bias,
            super::analog_tasks::FrequencyModelPoint {
                analysis: 1,
                frequency: 0.0,
                final_step: true,
            },
            abort,
            solve,
        )?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        abort.observe_progress(1.0);
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }

        let probe_label = if output_is_current {
            format!("I({output_node})")
        } else {
            match reference_node {
                Some(reference) => format!("V({output_node},{reference})"),
                None => format!("V({output_node})"),
            }
        };

        Ok(TransferFunctionResult::new(
            &probe_label,
            input_source,
            gain,
            match (voltage_input.is_some(), output_is_current) {
                (true, true) => crate::signal_unit::SignalUnit::Siemens,
                (false, false) => crate::signal_unit::SignalUnit::Ohm,
                _ => crate::signal_unit::SignalUnit::Dimensionless,
            },
            input_impedance,
            output_impedance,
        ))
    }
}

/// Where one independent source enters the small-signal equations: the rows
/// a unit excitation writes, scaled by the authored source multiplicity.
struct SourceRows {
    name: String,
    quantity: TransferSourceQuantity,
    scale: Value,
    positive: Option<usize>,
    negative: Option<usize>,
}

impl SourceRows {
    /// Every independent source of `circuit`: a voltage source drives its
    /// branch equation; a current source flows from its + terminal through
    /// itself into its - terminal, so it enters the - node and leaves the +.
    fn of(circuit: &CircuitData) -> Result<Vec<Self>, SimulationError> {
        let mut rows = Vec::new();
        for (index, name) in circuit.voltage_sources.names.iter().enumerate() {
            if circuit.voltage_source_is_meter(index) {
                continue;
            }
            let branch = circuit.voltage_sources.branch_indices[index];
            let row = circuit
                .get_branch_matrix_index(branch)
                .checked_sub(1)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "transfer-function source '{name}' has no equation row"
                    ))
                })?;
            rows.push(Self {
                name: name.clone(),
                quantity: TransferSourceQuantity::Voltage,
                scale: 1.0,
                positive: Some(row),
                negative: None,
            });
        }
        for (index, name) in circuit.current_sources.names.iter().enumerate() {
            rows.push(Self {
                name: name.clone(),
                quantity: TransferSourceQuantity::Current,
                // Match AC 1 on the authored source. Impedance and input
                // noise still refer to the total terminal current.
                scale: circuit
                    .current_sources
                    .dc_multipliers
                    .get(&index)
                    .copied()
                    .unwrap_or(1.0),
                positive: circuit.current_sources.node_neg[index].checked_sub(1),
                negative: circuit.current_sources.node_pos[index].checked_sub(1),
            });
        }
        Ok(rows)
    }

    /// With `z = A^-T c` for the output selector `c`, the transfer
    /// `c^T A^-1 b` from this source's unit excitation `b` is `z^T b`: the
    /// ordinary transpose, never the conjugate.
    fn transfer(&self, adjoint: &[Complex64]) -> Result<Complex64, SimulationError> {
        let at = |row: Option<usize>| {
            row.and_then(|row| adjoint.get(row).copied())
                .unwrap_or_default()
        };
        let response = (at(self.positive) - at(self.negative)) * self.scale;
        if !response.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Non-finite swept transfer from source '{}'",
                self.name
            )));
        }
        Ok(response)
    }
}

impl Engine {
    /// Run the swept transfer function: the transfer from every independent
    /// source to one output, at every frequency of `frequencies`.
    ///
    /// One transpose solve per frequency serves every source. The output
    /// selector `c` (a unit at the output node, less one at its reference,
    /// or a unit on the output element's branch current) is solved against
    /// the transposed small-signal matrix, and each source's transfer is read
    /// off that adjoint at the rows the source writes. Each curve equals an
    /// AC run with that source alone driven at AC 1.
    pub fn run_swept_transfer_function_with_abort(
        &self,
        netlist: &Netlist,
        output_node: &str,
        reference_node: Option<&str>,
        output_is_current: bool,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<SweptTransferResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        super::ac::validate_ac_frequencies(frequencies)?;
        let engine = self.resolved_for_netlist(netlist);
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let output_node = if output_is_current {
            output_node
        } else {
            netlist.ground_policy().canonical_node(output_node)
        };
        let reference_node =
            reference_node.map(|node| netlist.ground_policy().canonical_node(node));
        let circuit =
            engine.transfer_circuit(netlist, output_is_current.then_some(output_node), abort)?;
        let sources = SourceRows::of(&circuit)?;
        if sources.is_empty() {
            return Err(SimulationError::Netlist(
                "The swept transfer function needs an independent source in the circuit".to_owned(),
            ));
        }
        let node_id = |name: &str| {
            let name = netlist.ground_policy().canonical_node(name);
            circuit.get_node_by_name(name).ok_or_else(|| {
                SimulationError::Netlist(format!(".TF references unknown node `{name}`"))
            })
        };
        let (selector_positive, selector_negative) = if output_is_current {
            let ordinal = circuit.get_branch_by_name(output_node).ok_or_else(|| {
                SimulationError::Netlist(format!(
                    ".TF output `{output_node}` has no branch current"
                ))
            })?;
            (circuit.get_branch_matrix_index(ordinal), 0)
        } else {
            (
                node_id(output_node)?,
                node_id(reference_node.unwrap_or("0"))?,
            )
        };
        let PreparedAc {
            mut circuit,
            mut matrix,
            linearization,
            ..
        } = engine.prepare_ac_circuit_with_excitation(
            netlist,
            circuit,
            None,
            super::CapabilityAnalysis::Tf,
            None,
            abort,
        )?;
        let size = circuit.matrix_size();
        engine.ensure_result_shape(
            frequencies.len(),
            sources.len().saturating_mul(2).saturating_add(1),
        )?;
        let mut selector = vec![Complex64::new(0.0, 0.0); size];
        for (node, value) in [(selector_positive, 1.0), (selector_negative, -1.0)] {
            if node > 0 {
                let entry = selector.get_mut(node - 1).ok_or_else(|| {
                    SimulationError::Circuit(
                        "the transfer-function output lies outside the solved system".into(),
                    )
                })?;
                *entry += Complex64::new(value, 0.0);
            }
        }
        let mut workspace = ComplexMatrix::from_real_structure(&matrix);
        let mut adjoint = vec![Complex64::new(0.0, 0.0); size];
        let mut solve = |circuit: &mut CircuitData,
                         frequency: Value,
                         final_step: bool|
         -> Result<Vec<Complex64>, SimulationError> {
            linearization.prepare_frequency(
                circuit,
                &mut workspace,
                frequency,
                final_step,
                abort,
            )?;
            if size > 0 {
                match workspace.solve_transpose_into(&selector, &mut adjoint) {
                    Ok(()) => {}
                    Err(crate::solver::SolverError::InaccurateSolution(_)) if size <= 64 => {
                        adjoint = workspace
                            .solve_dense_extended_transpose(&selector)
                            .map_err(SimulationError::Solver)?;
                    }
                    Err(error) => return Err(SimulationError::Solver(error)),
                }
            }
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            sources
                .iter()
                .map(|source| source.transfer(&adjoint))
                .collect()
        };
        let mut transfers = vec![Vec::with_capacity(frequencies.len()); sources.len()];
        let accepted_per_point =
            circuit.has_point_analog_tasks() || (size == 0 && circuit.has_any_veriloga_devices());
        for (index, &frequency) in frequencies.iter().enumerate() {
            let final_step = index + 1 == frequencies.len();
            let point = if accepted_per_point {
                let mut point_circuit = circuit.clone();
                Self::solve_accepted_frequency_point(
                    &mut point_circuit,
                    &mut matrix,
                    &linearization.bias,
                    super::analog_tasks::FrequencyModelPoint {
                        analysis: 1,
                        frequency,
                        final_step,
                    },
                    abort,
                    |point, final_step| solve(point, frequency, final_step),
                )?
            } else {
                solve(&mut circuit, frequency, final_step)?
            };
            for (curve, value) in transfers.iter_mut().zip(point) {
                curve.push(value);
            }
            abort.observe_progress((index + 1) as f64 / frequencies.len() as f64);
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let output = if output_is_current {
            format!("I({output_node})")
        } else {
            match reference_node {
                Some(reference) => format!("V({output_node},{reference})"),
                None => format!("V({output_node})"),
            }
        };
        Ok(SweptTransferResult {
            output,
            output_is_current,
            frequencies: frequencies.to_vec(),
            sources: sources
                .into_iter()
                .zip(transfers)
                .map(|(source, transfer)| SourceTransfer {
                    source: source.name,
                    quantity: source.quantity,
                    transfer,
                })
                .collect(),
        })
    }
}

fn ac_result(circuit: &CircuitData, solution: Vec<Complex64>) -> AcResult {
    let num_nodes = circuit.num_nodes();
    let currents = circuit.ac_branch_currents(&solution, 0.0);
    AcResult {
        unlisted_labels: Default::default(),
        frequency: 0.0,
        node_names: circuit.node_names_sorted().into(),
        branch_names: circuit.ac_branch_names().into(),
        voltages: solution[..num_nodes].to_vec(),
        currents,
    }
}

fn is_ground(node: &str) -> bool {
    node == "0"
}

fn node_voltage(solution: &AcResult, node: &str) -> Result<Value, SimulationError> {
    if is_ground(node) {
        return Ok(0.0);
    }
    solution
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(node))
        .and_then(|idx| solution.voltages.get(idx))
        .map(|value| value.re)
        .ok_or_else(|| SimulationError::Netlist(format!(".TF references unknown node `{node}`")))
}

fn voltage_difference(
    solution: &AcResult,
    positive: &str,
    reference: Option<&str>,
) -> Result<Value, SimulationError> {
    let pos = node_voltage(solution, positive)?;
    let neg = match reference {
        Some(node) => node_voltage(solution, node)?,
        None => 0.0,
    };
    Ok(pos - neg)
}

fn branch_current(solution: &AcResult, element: &str) -> Option<Value> {
    solution
        .branch_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(element))
        .and_then(|idx| solution.currents.get(idx))
        .map(|value| value.re)
}
