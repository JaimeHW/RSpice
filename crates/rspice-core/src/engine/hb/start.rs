//! Where a transient of the circuit starts, for the charges harmonic balance
//! finds nothing to settle.

use super::*;
use std::collections::HashMap;

/// The names of the nodes and of the branches.
type UnknownNames = (Vec<String>, Vec<String>);

impl Engine {
    /// Solve with `solve`, giving `solver` the circuit's start if a charge of
    /// the solution keeps its value from there.
    pub(super) fn hb_solve_from_start(
        &self,
        (netlist, config): (&Netlist, &HbConfig),
        solver: &mut HbSolver,
        operating_point: Option<&super::super::PeriodicDcOperatingPointSeed>,
        nodes: &[String],
        abort: &dyn AbortSignal,
        mut solve: impl FnMut(&mut HbSolver) -> Result<(), crate::analysis::HbError>,
    ) -> Result<Result<(), crate::analysis::HbError>, SimulationError> {
        let mut solve = |solver: &mut HbSolver| match solve(solver) {
            Err(error) if error.is_convergence_failure() => {
                Err(solver.growing_charge(abort).unwrap_or(error))
            }
            solved => solved,
        };
        let solved = solve(solver);
        if solved.is_ok() || !solver.start_is_missing() {
            return Ok(solved);
        }
        let start = match operating_point {
            Some(seed) => Ok((
                (seed.node_names().to_vec(), seed.branch_names().to_vec()),
                seed.solution().to_vec(),
            )),
            None => {
                let period = config.fundamental_freq.recip();
                let basis = crate::circuit::SourceTimeBasis {
                    tstep: period / (2 * config.num_harmonics + 1) as Value,
                    tstop: period,
                };
                self.hb_transient_start(netlist, basis, abort)
            }
        };
        let (names, solution) = match start {
            Ok(start) => start,
            Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
            Err(error) => {
                return match solver.growing_charge(abort) {
                    Some(refusal) => Ok(Err(refusal)),
                    None => Err(error),
                };
            }
        };
        let branches = &solver.exact_mna_branch_names()[..solver.physical_branch_count()];
        let start = named_values((&names.0, &names.1), &solution, (nodes, branches));
        solver.set_start_solution(start);
        Ok(solve(solver))
    }

    /// The names of the nodes and branches of the circuit of `netlist`, and
    /// where a transient starts them. A winding across sources that do not
    /// cancel there has no current, which is not a number.
    pub(super) fn hb_transient_start(
        &self,
        netlist: &Netlist,
        basis: crate::circuit::SourceTimeBasis,
        abort: &dyn AbortSignal,
    ) -> Result<(UnknownNames, Vec<Value>), SimulationError> {
        let mut circuit = self.build_time_domain_circuit_with_abort(netlist, abort)?;
        circuit.set_independent_source_context(
            basis,
            self.source_rules(netlist),
            self.config.resource_limits,
        );
        let mut matrix = self.build_matrix(&circuit)?;
        circuit.link_indices(&matrix);
        #[cfg(feature = "veriloga")]
        circuit
            .prepare_veriloga_timepoint(
                0.0,
                0.0,
                &crate::numerics::integration::CompanionCoefficients::backward_euler(),
                true,
                false,
            )
            .map_err(SimulationError::Circuit)?;
        #[cfg(feature = "veriloga-builtins-base")]
        circuit
            .generated_veriloga_devices_mut()
            .set_analysis_step(true, false);
        let mut solution = self.transient_start(netlist, &mut circuit, &mut matrix, abort)?;
        let windings = &circuit.inductors;
        for (index, ordinal) in windings.branch_indices.iter().enumerate() {
            if let Some(resistance) = windings.dc_loop_resistance(index) {
                let current = &mut solution[circuit.num_nodes() + ordinal - 1];
                if (resistance * *current).abs() > self.voltage_abstol() {
                    *current = Value::NAN;
                }
            }
        }
        Ok((
            (circuit.node_names_sorted(), circuit.branch_names_sorted()),
            solution,
        ))
    }
}

impl Engine {
    /// The charges that `circuit` leaves open over the period, from the
    /// solutions of its nodes and branches at some of its times and the values
    /// of its expression integrals. None where harmonic balance has no form
    /// of the circuit with this many harmonics.
    pub(in crate::engine) fn open_charges_of(
        &self,
        circuit: &CircuitData,
        (fundamental, harmonics): (Value, usize),
        solutions: &[(Value, Vec<Value>)],
        integrals: &[Value],
        abort: &dyn AbortSignal,
    ) -> Option<crate::analysis::harmonic_balance::OpenChargeReport> {
        if periodic_capability::summarize(&periodic_capability::hb_residual_gaps(circuit)).is_some()
            || periodic_capability::summarize(&periodic_capability::hb_descriptor_gaps(circuit))
                .is_some()
        {
            return None;
        }
        let count = circuit.num_nodes();
        let mut solver = self
            .new_hb_solver(HbConfig::new(fundamental).with_harmonics(harmonics), count)
            .ok()?;
        let names = self.hb_build_node_names(circuit, count);
        solver.set_node_names(names.clone());
        self.hb_stamp_resistors(circuit, &mut solver);
        self.hb_stamp_capacitors(circuit, &mut solver);
        self.hb_stamp_periodic_mna_branches(circuit, &mut solver)
            .ok()?;
        if periodic_capability::has_exact_periodic_nonlinear_devices(circuit) {
            self.hb_stamp_supported_nonlinear_devices(
                circuit,
                &mut solver,
                count,
                BehavioralBasis::Periodic {
                    autonomous: false,
                    retained: false,
                    abort,
                },
            )
            .ok()?;
        }
        let physical = solver.physical_branch_count();
        let unknowns = count + solver.exact_mna_branches().len();
        let branches = &solver.exact_mna_branch_names()[..physical];
        let known = (circuit.node_names_sorted(), circuit.branch_names_sorted());
        let states = solutions
            .iter()
            .map(|(time, solution)| {
                let mut state = named_values((&known.0, &known.1), solution, (&names, branches));
                for value in &mut state {
                    if !value.is_finite() {
                        *value = 0.0;
                    }
                }
                state.extend(integrals);
                state.resize(unknowns, 0.0);
                (*time, state)
            })
            .collect::<Vec<_>>();
        solver.open_charge_report(&states, abort).ok()
    }
}

/// The values of `wanted`, nodes and then branches, by name. One `known` has
/// not is not a number.
pub(super) fn named_values(
    known: (&[String], &[String]),
    values: &[Value],
    wanted: (&[String], &[String]),
) -> Vec<Value> {
    let place = |names: &[String], first: usize| {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.to_ascii_uppercase(), first + index))
            .collect::<HashMap<_, _>>()
    };
    let nodes = place(known.0, 0);
    let branches = place(known.1, known.0.len());
    let read = |places: &HashMap<String, usize>, name: &String| {
        places
            .get(&name.to_ascii_uppercase())
            .and_then(|&index| values.get(index))
            .copied()
            .unwrap_or(Value::NAN)
    };
    wanted
        .0
        .iter()
        .map(|name| read(&nodes, name))
        .chain(wanted.1.iter().map(|name| read(&branches, name)))
        .collect()
}
