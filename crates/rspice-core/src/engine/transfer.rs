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
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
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
            .position(|name| name.eq_ignore_ascii_case(input_source))
            .map(|index| {
                [
                    circuit.current_sources.node_neg[index],
                    circuit.current_sources.node_pos[index],
                ]
            });
        let excitation = if voltage_input.is_some() {
            AcExcitation::for_port(&circuit, input_source)?
        } else if let Some([p, n]) = current_input {
            AcExcitation::current_probe(&circuit, p, n)?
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
        let output_nodes = if output_is_current {
            None
        } else {
            Some([
                node_id(output_node)?,
                node_id(reference_node.unwrap_or("0"))?,
            ])
        };
        let (output_probe, direct) = match output_nodes {
            Some([p, n]) => (AcExcitation::current_probe(&circuit, p, n)?, 0.),
            None => AcExcitation::dc_terminal_probe(&circuit, output_node)?,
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
        circuit.linearize_for_dc_transfer();
        let mut workspace = ComplexMatrix::from_real_structure(&matrix);
        let solve = |circuit: &mut CircuitData, final_step| {
            linearization.prepare_frequency(circuit, &mut workspace, 0.0, final_step, abort)?;
            let solution = if circuit.matrix_size() == 0 {
                Vec::new()
            } else {
                linearization.solve(&mut workspace, &excitation, abort)?
            };
            // Keep the solved branch equations until the voltage probes
            // have been read. Only public currents need lead projection.
            let (names, drive) = if output_is_current || voltage_input.is_some() {
                (
                    circuit.ac_branch_names(),
                    ac_branch_currents(circuit, &workspace, &solution, excitation.rhs(), 0.),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            let branch_current = |currents: &[Complex64], element: &str| {
                names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(element))
                    .and_then(|idx| currents.get(idx))
                    .map(|value| value.re)
            };
            let mut projection = OutputProjection::default();
            abort.observe_progress(0.5);
            let gain = if let Some(nodes) = output_nodes {
                projection
                    .read(&workspace, circuit, nodes, &solution, excitation.rhs())
                    .re
            } else {
                branch_current(&drive, output_node).ok_or_else(|| {
                    SimulationError::Netlist(format!(
                        ".TF output `{output_node}` has no branch current"
                    ))
                })?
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
                let nodes = current_input.expect("validated independent current source");
                OutputProjection::default()
                    .read(&workspace, circuit, nodes, &solution, excitation.rhs())
                    .re
            };
            let output_impedance = if output_is_current
                && output_node.eq_ignore_ascii_case(input_source)
            {
                // ngspice reuses Zin when the input and current probe are the
                // same source, before applying its general branch sentinel.
                input_impedance
            } else {
                let solution = if circuit.matrix_size() == 0 {
                    Vec::new()
                } else {
                    linearization.solve(&mut workspace, &output_probe, abort)?
                };
                if let Some(nodes) = output_nodes {
                    projection
                        .read(&workspace, circuit, nodes, &solution, output_probe.rhs())
                        .re
                } else {
                    let output =
                        ac_branch_currents(circuit, &workspace, &solution, output_probe.rhs(), 0.);
                    let current = branch_current(&output, output_node).ok_or_else(|| {
                        SimulationError::Netlist(format!(
                            ".TF output `{output_node}` has no branch current"
                        ))
                    })?;
                    1.0 / (current + direct).max(1.0 / NGSPICE_INFINITE_IMPEDANCE)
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
    fn transfer(
        &self,
        adjoint: &[Complex64],
        direct: impl FnOnce([usize; 2], Value) -> Result<Complex64, SimulationError>,
    ) -> Result<Complex64, SimulationError> {
        let at = |row: Option<usize>| {
            row.and_then(|row| adjoint.get(row).copied())
                .unwrap_or_default()
        };
        let (a, b) = (at(self.positive), at(self.negative));
        let response = if let (Some(p), Some(n)) = (self.positive, self.negative)
            && p != n
            && self.scale != 0.
            && cancellation(a, b)
        {
            direct([p, n], self.scale)?
        } else {
            (a - b) * self.scale
        };
        if !response.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Non-finite swept transfer from source '{}'",
                self.name
            )));
        }
        Ok(response)
    }
}

/// Reuse factors and buffers when a differential drive or an output
/// loses its voltage difference to common-mode rounding.
#[derive(Default)]
pub(super) struct DirectTransfer {
    rhs: Vec<Complex64>,
    solution: Vec<Complex64>,
    repeated: std::collections::HashMap<([usize; 2], u64), Complex64>,
    pub(super) projection: OutputProjection,
}

pub(super) use crate::analysis::ac::cancellation;

fn terminal_voltages(solution: &[Complex64], nodes: [usize; 2]) -> [Complex64; 2] {
    nodes.map(|i| {
        i.checked_sub(1)
            .map_or(Complex64::default(), |row| solution[row])
    })
}

/// Project the public AC currents while the original drive is available.
/// Adjacent plate and shunt terms can share a recovered voltage. Never
/// search the circuit for a path per lead or carry a drop between solves.
pub(super) fn ac_branch_currents(
    circuit: &CircuitData,
    matrix: &ComplexMatrix,
    solution: &[Complex64],
    rhs: &[Complex64],
    omega: Value,
) -> Vec<Complex64> {
    let probe = TerminalProbe::default();
    circuit.ac_branch_currents_with_voltage(solution, omega, |nodes| {
        probe.read(matrix, circuit, nodes, solution, rhs)
    })
}

/// A one-pair cache scoped to a single solution and its original RHS.
#[derive(Default)]
pub(super) struct TerminalProbe {
    previous: std::cell::Cell<Option<([usize; 2], Complex64)>>,
}

impl TerminalProbe {
    pub(super) fn read(
        &self,
        matrix: &ComplexMatrix,
        circuit: &CircuitData,
        nodes: [usize; 2],
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Complex64 {
        let [a, b] = terminal_voltages(solution, nodes);
        if nodes[0] != 0 && nodes[1] != 0 && nodes[0] != nodes[1] && cancellation(a, b) {
            if let Some((pair, drop)) = self.previous.get()
                && nodes == pair
            {
                return drop;
            }
            let drop = branch_voltage_drop(matrix, circuit, nodes, solution, rhs).unwrap_or(a - b);
            self.previous.set(Some((nodes, drop)));
            return drop;
        }
        a - b
    }
}

impl DirectTransfer {
    pub(super) fn begin_point(&mut self) {
        self.projection = OutputProjection::default();
        self.repeated.clear();
    }

    fn cached(&self, [p, n]: [usize; 2], drive: Value) -> Option<Complex64> {
        let key = drive.to_bits();
        self.repeated
            .get(&([p, n], key))
            .copied()
            .or_else(|| self.repeated.get(&([n, p], key)).map(|value| -*value))
    }

    /// For a voltage observation every branch column has zero transpose
    /// drive, including when the output is single-ended. Reuse the input's
    /// transfer or recover a Norton gain without a solve per noise source.
    pub(super) fn recovered(
        &self,
        matrix: &ComplexMatrix,
        circuit: &CircuitData,
        adjoint: &[Complex64],
        [p, n]: [usize; 2],
        drive: Value,
        selector: Option<&[Complex64]>,
    ) -> Option<Complex64> {
        if let Some(value) = self.cached([p, n], drive) {
            return Some(value);
        }
        let response = adjoint_branch_drop(matrix, circuit, [p, n], adjoint, &[])
            .or_else(|| series_lead_drop(matrix, circuit, [p, n], adjoint, selector?, true))?
            * drive;
        response.is_finite().then_some(response)
    }

    pub(super) fn solve(
        &mut self,
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        adjoint: &[Complex64],
        (input, drive): ([usize; 2], Value),
        output: [usize; 2],
        admit: impl FnOnce() -> Result<(), SimulationError>,
    ) -> Result<Complex64, SimulationError> {
        let prior = if self.projection.branch_selector {
            self.recovered(matrix, circuit, adjoint, input, drive, None)
        } else {
            self.cached(input, drive)
        };
        if let Some(value) = prior {
            return Ok(value);
        }
        admit()?;
        let [p, n] = input;
        self.rhs.resize(circuit.matrix_size(), Complex64::default());
        self.rhs[p].re = drive;
        self.rhs[n].re = -drive;
        matrix
            .solve_into(&self.rhs, &mut self.solution)
            .map_err(SimulationError::Solver)?;
        let response = self
            .projection
            .read(matrix, circuit, output, &self.solution, &self.rhs);
        self.rhs[p].re = 0.;
        self.rhs[n].re = 0.;
        self.repeated.insert((input, drive.to_bits()), response);
        Ok(response)
    }
}

/// A path represents one observation for one stamped matrix. The same
/// coefficients apply to the authored AC drive and each unit excitation.
#[derive(Default)]
pub(super) struct OutputProjection {
    path: Option<Vec<BranchVoltage>>,
    branch_selector: bool,
}

impl OutputProjection {
    /// A port's source drives its plane through a series resistor. When
    /// the resistor has no branch row, an unloaded internal node still
    /// gives its voltage drop from the source current. Otherwise let the
    /// ordinary branch path read the realized circuit.
    pub(super) fn read_port(
        &mut self,
        matrix: &ComplexMatrix,
        circuit: &CircuitData,
        output: [usize; 2],
        source: &str,
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Complex64 {
        if self.path.is_none()
            && let Some(path) = unloaded_port(matrix, circuit, output, source)
        {
            self.path = Some(path);
        }
        self.read(matrix, circuit, output, solution, rhs)
    }

    /// For a weakly loaded differential port, driving one ampere into
    /// the adjoint can send nearly all of it down the measured branch.
    /// The remainder is then lost in KCL. For a path of branch rows s,
    /// cᵀ x = sum(Z I) + sᵀ rhs. Solve Aᵀ y = sum(Z e_I) and restore s.
    pub(super) fn solve_adjoint(
        &mut self,
        matrix: &mut ComplexMatrix,
        circuit: &CircuitData,
        output: [usize; 2],
        selector: &mut [Complex64],
        adjoint: &mut Vec<Complex64>,
        retry: impl FnOnce() -> Result<(), SimulationError>,
    ) -> Result<(), SimulationError> {
        if let [Some(p), Some(n)] = output.map(|i| i.checked_sub(1))
            && p != n
            && let Some((first, g)) = terminal_branch(matrix, circuit, p)
            && let Some((last, h)) = terminal_branch(matrix, circuit, n)
        {
            let path = self
                .path
                .get_or_insert_with(|| impedance_path(circuit, matrix, output));
            let z: Value = path.iter().map(|step| step.impedance.norm()).sum();
            if path.last().is_some_and(|step| step.row == first)
                && path.first().is_some_and(|step| step.row == last)
                && (g + h) * z < 1e-7
            {
                selector[p].re = 0.;
                selector[n].re = 0.;
                for step in path.iter() {
                    selector[step.row] = step.impedance;
                }
                let solved = matrix.solve_transpose_into(selector, adjoint);
                for step in path.iter() {
                    selector[step.row] = Complex64::default();
                }
                selector[p].re = 1.;
                selector[n].re = -1.;
                // A dependent path can defeat the local impedance estimate.
                // Protect a small transfer at the measured branch itself.
                if solved.is_ok()
                    && !path
                        .iter()
                        .any(|step| cancellation(adjoint[step.row], Complex64::new(-step.sign, 0.)))
                {
                    for step in path.iter() {
                        adjoint[step.row].re += step.sign;
                    }
                    self.branch_selector = true;
                    return Ok(());
                }
                retry()?;
            }
        }
        matrix
            .solve_transpose_into(selector, adjoint)
            .map_err(SimulationError::Solver)
    }

    pub(super) fn read(
        &mut self,
        matrix: &ComplexMatrix,
        circuit: &CircuitData,
        output: [usize; 2],
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Complex64 {
        let [a, b] = terminal_voltages(solution, output);
        if output[0] != output[1] && cancellation(a, b) {
            if self.path.as_ref().is_none_or(Vec::is_empty)
                && let Some(drop) = branch_voltage_drop(matrix, circuit, output, solution, rhs)
            {
                return drop;
            }
            // Terminal voltages may coincide after rounding. Currents and
            // imposed voltages retain small drops across series elements.
            let path = self
                .path
                .get_or_insert_with(|| impedance_path(circuit, matrix, output));
            let mut drop = Complex64::default();
            let mut rest = Complex64::default();
            let mut scale = 0.;
            for &BranchVoltage {
                row,
                impedance,
                sign,
            } in path.iter()
            {
                for term in [solution[row] * impedance, rhs[row] * sign] {
                    scale += term.re.abs().max(term.im.abs());
                    crate::numerics::compensated_add(&mut drop.re, &mut rest.re, term.re);
                    crate::numerics::compensated_add(&mut drop.im, &mut rest.im, term.im);
                }
            }
            if !path.is_empty() && scale < a.re.abs().max(a.im.abs()) {
                return drop + rest;
            }
        }
        a - b
    }
}

#[derive(Clone, Copy)]
struct BranchVoltage {
    row: usize,
    impedance: Complex64,
    sign: Value,
}

/// A unique incident branch and the total absolute nodal coefficients
/// loading the terminal. Reject other branch controls at this endpoint.
fn terminal_branch(
    matrix: &ComplexMatrix,
    circuit: &CircuitData,
    node: usize,
) -> Option<(usize, Value)> {
    let mut branch = None;
    let mut loading = 0.;
    let nodes = circuit.num_nodes();
    for (column, value) in matrix.row_entries(node).ok()? {
        if value == Complex64::default() {
            continue;
        }
        if column < nodes {
            loading += value.norm();
        } else if column < nodes + circuit.num_branches()
            && value.im == 0.
            && value.re.abs() == 1.
            && branch.is_none()
        {
            branch = Some(column);
        } else {
            return None;
        }
    }
    Some((branch?, loading))
}

/// Recover the difference from an equation with opposite coefficients.
/// Only prefer this form if the remaining terms have lower magnitude
/// than the common mode. Include controls, coupling and any direct drive.
fn equation_drop<T: Copy + Into<Complex64>>(
    [p, n]: [usize; 2],
    solution: &[T],
    entries: impl Iterator<Item = (usize, T)>,
    drive: T,
) -> Option<Complex64> {
    let drive: Complex64 = drive.into();
    let common: Complex64 = solution[p].into();
    let mut plus = Complex64::default();
    let mut minus = Complex64::default();
    let mut sum = -drive;
    let mut rest = Complex64::default();
    let mut scale = drive.re.abs().max(drive.im.abs());
    for (i, coefficient) in entries {
        let coefficient: Complex64 = coefficient.into();
        if i == p {
            plus = coefficient;
        } else if i == n {
            minus = coefficient;
        } else {
            let sample: Complex64 = solution[i].into();
            let term = coefficient * sample;
            scale += term.re.abs().max(term.im.abs());
            crate::numerics::compensated_add(&mut sum.re, &mut rest.re, term.re);
            crate::numerics::compensated_add(&mut sum.im, &mut rest.im, term.im);
        }
    }
    if plus.im == 0.
        && plus == -minus
        && scale < plus.re.abs() * common.re.abs().max(common.im.abs())
    {
        let drop = -(sum + rest) / plus.re;
        return drop.is_finite().then_some(drop);
    }
    None
}

/// Read a DC derivative while the Jacobian and this direction's RHS are
/// still available. The steady source biases do not apply to a tangent.
pub(super) fn dc_tangent_drop(
    matrix: &crate::solver::StaticMatrix,
    branches: std::ops::Range<usize>,
    output: [usize; 2],
    solution: &[Value],
    rhs: &[Value],
) -> Option<Value> {
    let [Some(p), Some(n)] = output.map(|i| i.checked_sub(1)) else {
        return None;
    };
    if p == n
        || p >= branches.start
        || n >= branches.start
        || (solution[p] - solution[n]).abs() >= 1e-7 * solution[p].abs().max(solution[n].abs())
    {
        return None;
    }
    let a = matrix.column_entries(p).ok()?;
    let b = matrix.column_entries(n).ok()?;
    for (row, value) in if a.len() <= b.len() { a } else { b } {
        if value.abs() == 1.
            && branches.contains(&row)
            && let Some(drop) = equation_drop(
                [p, n],
                solution,
                matrix.row_entries(row).ok()?,
                *rhs.get(row)?,
            )
        {
            return (drop.re != solution[p] - solution[n]).then_some(drop.re);
        }
    }
    None
}

/// For a series lead, one terminal can have just a conductance to the
/// other terminal and the incidence of a branch. Use that KCL equation
/// or its transposed counterpart with the original right hand side.
#[cold]
fn series_lead_drop(
    matrix: &ComplexMatrix,
    circuit: &CircuitData,
    terminals: [usize; 2],
    solution: &[Complex64],
    rhs: &[Complex64],
    transpose: bool,
) -> Option<Complex64> {
    fn triple(
        mut entries: impl ExactSizeIterator<Item = (usize, Complex64)>,
    ) -> Option<[(usize, Complex64); 3]> {
        (entries.len() == 3).then_some(())?;
        Some([entries.next()?, entries.next()?, entries.next()?])
    }
    let nodes = circuit.num_nodes();
    let branches = nodes..nodes + circuit.num_branches();
    for node in terminals {
        let entries = if transpose {
            triple(matrix.column_entries(node).ok()?)
        } else {
            triple(matrix.row_entries(node).ok()?)
        };
        let Some(entries) = entries else { continue };
        // A shunt hidden in the diagonal can be the entire return
        // path. Never infer equal coefficients from their high parts.
        if entries.iter().any(|&(i, _)| {
            if transpose {
                matrix.has_stamp_remainder(i, node)
            } else {
                matrix.has_stamp_remainder(node, i)
            }
        }) {
            continue;
        }
        if entries
            .iter()
            .any(|&(i, x)| branches.contains(&i) && x.re.abs() == 1.0 && x.im == 0.0)
            && let Some(drop) =
                equation_drop(terminals, solution, entries.into_iter(), *rhs.get(node)?)
        {
            return Some(drop);
        }
    }
    None
}

/// Try only branch equations incident on the less connected terminal.
fn branch_voltage_drop(
    matrix: &ComplexMatrix,
    circuit: &CircuitData,
    output: [usize; 2],
    solution: &[Complex64],
    rhs: &[Complex64],
) -> Option<Complex64> {
    let [Some(p), Some(n)] = output.map(|i| i.checked_sub(1)) else {
        return None;
    };
    let nodes = circuit.num_nodes();
    let a = matrix.column_entries(p).ok()?;
    let b = matrix.column_entries(n).ok()?;
    for (row, value) in if a.len() <= b.len() { a } else { b } {
        if value.im == 0.
            && value.re.abs() == 1.
            && (nodes..nodes + circuit.num_branches()).contains(&row)
            && let Some(drop) = equation_drop(
                [p, n],
                solution,
                matrix.row_entries(row).ok()?,
                *rhs.get(row)?,
            )
        {
            return Some(drop);
        }
    }
    series_lead_drop(matrix, circuit, [p, n], solution, rhs, false)
}

/// A column with opposite terminal coefficients and zero transpose RHS
/// gives the adjoint difference directly, including any F/H control terms.
/// Current observations exclude their sorted selector rows.
pub(super) fn adjoint_branch_drop(
    matrix: &ComplexMatrix,
    circuit: &CircuitData,
    [p, n]: [usize; 2],
    adjoint: &[Complex64],
    selector_rows: &[usize],
) -> Option<Complex64> {
    let nodes = circuit.num_nodes();
    let a = matrix.row_entries(p).ok()?;
    let b = matrix.row_entries(n).ok()?;
    for (row, value) in if a.len() <= b.len() { a } else { b } {
        if value.im != 0.
            || value.re == 0.
            || !(nodes..nodes + circuit.num_branches()).contains(&row)
            || selector_rows.binary_search(&row).is_ok()
        {
            continue;
        }
        if let Some(drop) = equation_drop(
            [p, n],
            adjoint,
            matrix.column_entries(row).ok()?,
            Complex64::default(),
        ) {
            return Some(drop);
        }
    }
    None
}

/// Read a branch equation of the form V(a) − V(b) = Z I + drive.
/// Any extra controls, coupling terms or other forms disqualify the row.
fn impedance_step(
    matrix: &ComplexMatrix,
    nodes: usize,
    a: usize,
    row: usize,
) -> Option<(usize, BranchVoltage)> {
    let mut z = Complex64::default();
    let mut sign = 0.;
    let mut other = None;
    for (index, value) in matrix.row_entries(row).ok()? {
        if value == Complex64::default() {
            continue;
        }
        if index == row {
            z = -value;
        } else if index == a && value.im == 0. && value.re.abs() == 1. {
            sign = value.re;
        } else if index < nodes && other.is_none() {
            other = Some((index, value));
        } else {
            return None;
        }
    }
    let (b, coefficient) = other?;
    (coefficient == Complex64::new(-sign, 0.)).then_some((
        b,
        BranchVoltage {
            row,
            impedance: z * sign,
            sign,
        },
    ))
}

/// The private node q has V(q) − V(n) = b_s and
/// G (V(q) − V(p)) + I_s = b_q. Validate both equations before using
/// V(p) − V(n) = b_s + (I_s − b_q) / G.
fn unloaded_port(
    matrix: &ComplexMatrix,
    circuit: &CircuitData,
    [p, n]: [usize; 2],
    source: &str,
) -> Option<Vec<BranchVoltage>> {
    let p = p.checked_sub(1)?;
    let row = circuit
        .get_branch_matrix_index(circuit.get_branch_by_name(source)?)
        .checked_sub(1)?;
    let (q, step) = impedance_step(matrix, circuit.num_nodes(), n.checked_sub(1)?, row)?;
    if step.sign != -1. || step.impedance != Complex64::default() || q == p {
        return None;
    }
    let (mut g, mut other, mut incidence) = (0., 0., 0.);
    for (col, value) in matrix.row_entries(q).ok()? {
        if value == Complex64::default() {
            continue;
        }
        if value.im != 0. {
            return None;
        }
        match col {
            i if i == q => g = value.re,
            i if i == p => other = value.re,
            i if i == row => incidence = value.re,
            _ => return None,
        }
    }
    let z = g.recip();
    if !(g > 0. && z.is_finite() && g == -other && incidence == 1.) {
        return None;
    }
    Some(vec![
        BranchVoltage {
            row,
            impedance: z.into(),
            sign: 1.,
        },
        BranchVoltage {
            row: q,
            impedance: Complex64::default(),
            sign: -z,
        },
    ])
}

/// Walk incident branch rows only. Each sweep point shares one output
/// path across all drives that need this recovery.
fn impedance_path(
    circuit: &CircuitData,
    matrix: &ComplexMatrix,
    output: [usize; 2],
) -> Vec<BranchVoltage> {
    use std::collections::{HashMap, VecDeque};
    let nodes = circuit.num_nodes();
    let [Some(from), Some(to)] = output.map(|i| i.checked_sub(1)) else {
        return Vec::new();
    };
    let mut queue = VecDeque::from([from]);
    let mut previous = HashMap::new();
    while let Some(a) = queue.pop_front() {
        let Ok(entries) = matrix.row_entries(a) else {
            break;
        };
        for (row, _) in entries {
            if !(nodes..nodes + circuit.num_branches()).contains(&row) {
                continue;
            }
            let Some((b, voltage)) = impedance_step(matrix, nodes, a, row) else {
                continue;
            };
            if b == from || previous.contains_key(&b) {
                continue;
            }
            previous.insert(b, (a, voltage));
            if b == to {
                let mut path = Vec::new();
                let mut node = to;
                while let Some(&(parent, voltage)) = previous.get(&node) {
                    path.push(voltage);
                    node = parent;
                }
                return path;
            }
            queue.push_back(b);
        }
    }
    Vec::new()
}

impl Engine {
    /// Run the swept transfer function: the transfer from every independent
    /// source to one output, at every frequency of `frequencies`.
    ///
    /// A shared transpose solve serves the sources at each frequency. The output
    /// selector `c` (a unit at the output node, less one at its reference,
    /// or a unit on the output element's branch current) is solved against
    /// the transposed small-signal matrix, and each source's transfer is read
    /// off that adjoint at the rows the source writes. A current drive whose
    /// two adjoint voltages nearly cancel reuses the factors for a forward solve.
    /// Each curve equals an AC run with that source alone driven at AC 1.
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
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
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
        let mut direct = DirectTransfer::default();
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
            direct.begin_point();
            if size > 0 {
                direct.projection.solve_adjoint(
                    &mut workspace,
                    circuit,
                    [selector_positive, selector_negative],
                    &mut selector,
                    &mut adjoint,
                    || {
                        if abort.is_aborted() {
                            Err(SimulationError::Aborted)
                        } else {
                            Ok(())
                        }
                    },
                )?;
            }
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            sources
                .iter()
                .map(|source| {
                    source.transfer(&adjoint, |input, scale| {
                        if abort.is_aborted() {
                            return Err(SimulationError::Aborted);
                        }
                        direct.solve(
                            &mut workspace,
                            circuit,
                            &adjoint,
                            (input, scale),
                            [selector_positive, selector_negative],
                            || Ok(()),
                        )
                    })
                })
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
