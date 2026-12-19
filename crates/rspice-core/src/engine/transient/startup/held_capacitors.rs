//! The initial-condition solve's capacitors that nothing else sets.
//!
//! A winding's `IC=` holds its current through the transient operating
//! point, so it is a current source there, and a capacitor with no IC is
//! open. A node those two alone reach, a tank's or a ladder's, then has
//! nothing that sets its voltage, and the operating point is singular. Such
//! a capacitor starts where `UIC` starts it: at its IC= voltage, or 0 V
//! without one. The solve holds it there and the transient integrates from
//! it, which is the textbook start of an LC tank, i(0) = I0 and v(0) = 0.
//!
//! LTspice settles the same nodes differently: its initial-condition solve
//! gives each winding with an IC the conductance of a 1 ps companion, L/1ps
//! in parallel with its current, which starts a 1 µH, 1 mA tank at -1000 V.
//! RSpice deliberately does not follow it.

use super::super::super::core::{StartupVoltageConstraint, StartupVoltageHints};
use super::{AbortSignal, Engine, SimulationError, Value};
use crate::circuit::CircuitData;
use crate::solver::StaticMatrix;

/// The capacitors held at the initial-condition solve, the equations that
/// hold them, and the node of each that nothing else sets.
struct Holds {
    constraints: Vec<StartupVoltageConstraint>,
    capacitors: Vec<usize>,
    nodes: Vec<usize>,
}

impl Engine {
    /// Solve the transient operating point again with every capacitor that
    /// nothing else sets held at its start, after the solve without them was
    /// refused. `None` when no such capacitor settles every node the build
    /// found unset; a node no capacitor reaches either is refused by name.
    pub(super) fn transient_op_holding_unset_capacitors(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        node_hints: &StartupVoltageHints,
        ic_constraints: &[StartupVoltageConstraint],
        refusal: &SimulationError,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let Some(components) = Self::unset_ic_components(circuit) else {
            return Ok(None);
        };
        let holds = match Self::capacitor_holds(circuit, matrix, &components) {
            Ok(holds) => holds,
            Err(unreached) => {
                if !matches!(
                    refusal,
                    SimulationError::Solver(crate::solver::SolverError::SingularMatrix)
                ) {
                    return Ok(None);
                }
                return Err(SimulationError::Circuit(format!(
                    "Nothing sets the voltage of {} at the initial-condition solve: once the \
                     inductors hold their initial currents, no element connects {} to ground, \
                     and no capacitor does either.",
                    Self::named_nodes(circuit, &unreached),
                    if unreached.len() == 1 { "it" } else { "them" },
                )));
            }
        };
        let mut constraints = ic_constraints.to_vec();
        constraints.extend_from_slice(&holds.constraints);
        let solved = if circuit.has_nonlinear_devices() {
            self.solve_nonlinear_transient_op_with_node_hints_and_abort(
                circuit,
                matrix,
                0.0,
                node_hints,
                &constraints,
                abort,
            )
        } else {
            self.solve_linear_transient_operating_point_with_constraints_and_abort(
                circuit,
                matrix,
                0.0,
                &constraints,
                abort,
            )
        };
        let solution = match solved {
            Ok(solution) => solution,
            Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
            Err(error) => {
                log::debug!("holding the unset capacitors did not solve either: {error}");
                return Ok(None);
            }
        };
        Self::note_held_capacitors(circuit, &holds);
        Ok(Some(solution.values))
    }

    /// The build's components of nodes that no element connects to ground
    /// once every winding holds its IC, by node number. `None` when there
    /// are none, or when one of them is a component the walk cannot be sure
    /// of: an element whose terminals' DC grouping it does not know, or a
    /// compiled module's terminal, may set it.
    fn unset_ic_components(circuit: &CircuitData) -> Option<Vec<Vec<usize>>> {
        let unset = circuit.ic_solve_unset_components.as_ref()?;
        if unset.is_empty() {
            return None;
        }
        unset
            .iter()
            .map(|component| {
                component
                    .iter()
                    .map(|name| circuit.get_node_by_name(name).filter(|&node| node > 0))
                    .collect::<Option<Vec<_>>>()
            })
            .collect()
    }

    /// One capacitor for every unset component, chosen in deck order from
    /// ground outward, so each component is held once, from a node already
    /// set: first the capacitors to ground, which hold their node from ground
    /// alone, then those to a node the circuit sets, then outward from each
    /// component as it is set. Each capacitor is looked at from each of its
    /// two components at most once. `Err` names the nodes of the components
    /// no capacitor reaches.
    fn capacitor_holds(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        components: &[Vec<usize>],
    ) -> Result<Holds, Vec<usize>> {
        let mut component_of = vec![None; circuit.num_nodes() + 1];
        for (index, nodes) in components.iter().enumerate() {
            for &node in nodes {
                component_of[node] = Some(index);
            }
        }
        let capacitors = &circuit.capacitors;
        // A Xyce IC= branch already holds its capacitor at the operating
        // point, and a capacitor on one component holds nothing.
        let mut touching: Vec<Vec<usize>> = vec![Vec::new(); components.len()];
        let mut candidates = Vec::new();
        for index in 0..capacitors.stamps.len() {
            let stamp = &capacitors.stamps[index];
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            if capacitors.ic_branch_indices[index].is_some() || component_of[p] == component_of[n] {
                continue;
            }
            for component in [component_of[p], component_of[n]].into_iter().flatten() {
                touching[component].push(index);
            }
            candidates.push(index);
        }
        let mut holds = Holds {
            constraints: Vec::new(),
            capacitors: Vec::new(),
            nodes: Vec::new(),
        };
        let mut set = vec![false; components.len()];
        let mut queue = std::collections::VecDeque::new();
        // Hold capacitor `index` if exactly one of its terminals is on a
        // component still unset and the clamp would pin that terminal.
        let hold = |index: usize, holds: &mut Holds, set: &mut [bool]| {
            let stamp = &capacitors.stamps[index];
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let unset_at = |node: usize| component_of[node].filter(|&component| !set[component]);
            let (unset, other, voltage) = match (unset_at(p), unset_at(n)) {
                (Some(_), None) => (p, n, capacitors.ic[index].unwrap_or(0.0)),
                (None, Some(_)) => (n, p, -capacitors.ic[index].unwrap_or(0.0)),
                _ => return None,
            };
            let constraint = StartupVoltageConstraint {
                positive: unset,
                negative: other,
                voltage,
            };
            // The clamp replaces the KCL row of the node it pins, which must
            // be the unset one.
            if Self::startup_constraint_clamp_orientation(circuit, matrix, &constraint).0 != unset {
                return None;
            }
            let component = component_of[unset]?;
            set[component] = true;
            holds.constraints.push(constraint);
            holds.capacitors.push(index);
            holds.nodes.push(unset);
            Some(component)
        };
        let to_ground = |index: &usize| {
            let stamp = &capacitors.stamps[*index];
            stamp.pp.row == 0 || stamp.nn.row == 0
        };
        for &index in candidates.iter().filter(|index| to_ground(index)) {
            queue.extend(hold(index, &mut holds, &mut set));
        }
        for &index in candidates.iter().filter(|index| !to_ground(index)) {
            let stamp = &capacitors.stamps[index];
            if component_of[stamp.pp.row].is_none() || component_of[stamp.nn.row].is_none() {
                queue.extend(hold(index, &mut holds, &mut set));
            }
        }
        while let Some(component) = queue.pop_front() {
            for &index in &touching[component] {
                queue.extend(hold(index, &mut holds, &mut set));
            }
        }
        let unreached: Vec<usize> = components
            .iter()
            .zip(&set)
            .filter(|(_, set)| !**set)
            .flat_map(|(nodes, _)| nodes.iter().copied())
            .collect();
        if unreached.is_empty() {
            Ok(holds)
        } else {
            Err(unreached)
        }
    }

    fn named_nodes(circuit: &CircuitData, nodes: &[usize]) -> String {
        let names = circuit.node_names_sorted();
        let named: Vec<&str> = nodes
            .iter()
            .filter_map(|&node| names.get(node - 1).map(String::as_str))
            .collect();
        format!(
            "{} {}",
            if named.len() == 1 { "node" } else { "nodes" },
            Self::listed(&named)
        )
    }

    fn listed(names: &[&str]) -> String {
        match names {
            [] => String::new(),
            [one] => (*one).to_owned(),
            [head @ .., last] => format!("{} and {last}", head.join(", ")),
        }
    }

    /// One notice for the run, naming every held capacitor and the nodes
    /// they set.
    fn note_held_capacitors(circuit: &CircuitData, holds: &Holds) {
        let capacitors: Vec<String> = holds
            .capacitors
            .iter()
            .map(|&index| circuit.capacitors.names[index].clone())
            .collect();
        let names = circuit.node_names_sorted();
        let nodes: Vec<String> = holds
            .nodes
            .iter()
            .filter_map(|&node| names.get(node - 1).cloned())
            .collect();
        let initial_voltages = holds
            .capacitors
            .iter()
            .any(|&index| circuit.capacitors.ic[index].is_some());
        let capacitor_names: Vec<&str> = capacitors.iter().map(String::as_str).collect();
        let node_names: Vec<&str> = nodes.iter().map(String::as_str).collect();
        let stated = crate::log_scope::warn_line!(
            "{}",
            crate::notice::held_capacitors_message(&capacitor_names, &node_names, initial_voltages)
        );
        crate::notice::record(
            crate::notice::EngineNotice::HeldCapacitors {
                capacitors,
                nodes,
                initial_voltages,
            },
            stated,
        );
    }
}
