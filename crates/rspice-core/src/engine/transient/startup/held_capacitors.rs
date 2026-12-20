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
    /// A winding with no current IC is shorted during the bias solve.
    /// Forcing a nonzero voltage across that short through a stiff clamp
    /// would turn the clamp current into the transient's initial flux.
    pub(super) fn winding_bias_ties(
        circuit: &CircuitData,
        ic: &[StartupVoltageConstraint],
    ) -> Vec<usize> {
        let mut tied = Vec::new();
        let windings = &circuit.inductors;
        if ic.is_empty() || windings.is_empty() {
            return tied;
        }
        let mut edges = ic.to_vec();
        let mut labels = vec![".IC"; ic.len()];
        for (i, name) in windings.names.iter().enumerate() {
            if windings.operating_point_ic(i).is_none() && windings.dc_loop_resistance(i).is_none()
            {
                edges.push(StartupVoltageConstraint {
                    positive: windings.node_pos[i],
                    negative: windings.node_neg[i],
                    voltage: 0.,
                });
                labels.push(name);
            }
        }
        let end_windings = edges.len();
        if end_windings == ic.len() {
            return tied;
        }
        let sources = &circuit.voltage_sources;
        for (i, name) in sources.names.iter().enumerate() {
            edges.push(StartupVoltageConstraint {
                positive: sources.node_pos[i],
                negative: sources.node_neg[i],
                voltage: sources.transient_value_at(i, 0.),
            });
            labels.push(name);
        }
        let mut potential = vec![0.; circuit.num_nodes() + 1];
        Self::visit_startup_components(&edges, |group| {
            for &(node, v) in group {
                potential[node] = v;
            }
        });
        for (index, edge) in edges.iter().enumerate() {
            let (p, n) = (potential[edge.positive], potential[edge.negative]);
            let scale = p.abs().max(n.abs()).max(edge.voltage.abs());
            if (p - n - edge.voltage).abs() <= 64. * Value::EPSILON * scale {
                continue;
            }
            let path = Self::startup_constraint_cycle(&edges, index);
            // A source alone may outvote .IC. That clamp current is not
            // integrated as stored energy by an ideal voltage source.
            if path.iter().any(|&i| i < ic.len())
                && path.iter().any(|i| (ic.len()..end_windings).contains(i))
            {
                for &i in &path {
                    if let Some(constraint) = ic.get(i) {
                        tied.push(constraint.positive);
                        if constraint.negative > 0 {
                            tied.push(constraint.negative);
                        }
                    }
                }
                let names = path
                    .into_iter()
                    .map(|i| labels[i])
                    .collect::<Vec<_>>()
                    .join(", ");
                log::warn!(
                    "Startup voltage conflict ({names}). The bias solve shorts inductors without a specified current. A 1 mOhm initial-condition tie can drive 1000 A per volt into the winding. Set its current with IC= or use .TRAN UIC with explicit initial voltages and currents."
                );
            }
        }
        tied.sort_unstable();
        tied.dedup();
        tied
    }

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
        let holds = match Self::capacitor_holds(circuit, &components) {
            Ok(holds) => holds,
            Err(unreached) => {
                if !matches!(
                    refusal,
                    SimulationError::Solver(crate::solver::SolverError::SingularMatrix)
                ) {
                    return Ok(None);
                }
                let floating: std::collections::HashSet<_> = unreached.iter().copied().collect();
                let touches = |p, n| floating.contains(&p) || floating.contains(&n);
                let windings = &circuit.inductors;
                let mut names = windings
                    .names
                    .iter()
                    .enumerate()
                    .filter_map(|(i, name)| {
                        touches(windings.node_pos[i], windings.node_neg[i]).then_some(name.as_str())
                    })
                    .collect::<Vec<_>>();
                names.extend(circuit.capacitors.stamps.iter().enumerate().filter_map(
                    |(i, stamp)| {
                        touches(stamp.pp.row, stamp.nn.row)
                            .then_some(circuit.capacitors.names[i].as_str())
                    },
                ));
                return Err(SimulationError::Circuit(format!(
                    "Nothing sets the voltage of {} at the initial-condition solve. \
                     Holding the winding currents leaves no path to ground through {}.",
                    Self::named_nodes(circuit, &unreached),
                    Self::listed(&names),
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
        Self::validate_held_capacitors(circuit, &components, &holds, &solution.values)?;
        Self::note_held_capacitors(circuit, &holds);
        Ok(Some(solution.values))
    }

    /// The fallback uses the same differential equations as a floating
    /// .IC group. Include their row folds before freezing the sparse pattern.
    pub(in crate::engine) fn floating_capacitor_holds(
        circuit: &CircuitData,
    ) -> Vec<StartupVoltageConstraint> {
        let Some(components) = Self::unset_ic_components(circuit) else {
            return Vec::new();
        };
        Self::capacitor_holds(circuit, &components)
            .map(|mut holds| {
                holds.constraints.retain(|c| c.negative != 0);
                holds.constraints
            })
            .unwrap_or_default()
    }

    /// The spanning forest chooses only one capacitor per unset component.
    /// Every authored IC touching it still has to agree, including omitted
    /// cycle edges and paths through ideal sources.
    fn validate_held_capacitors(
        circuit: &CircuitData,
        components: &[Vec<usize>],
        holds: &Holds,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let caps = &circuit.capacitors;
        let mut unset = vec![false; circuit.num_nodes() + 1];
        for &node in components.iter().flatten() {
            unset[node] = true;
        }
        let voltage = |node: usize| if node == 0 { 0. } else { solution[node - 1] };
        for (index, stamp) in caps.stamps.iter().enumerate() {
            let (p, n) = (stamp.pp.row, stamp.nn.row);
            let Some(initial) = caps.ic[index] else {
                continue;
            };
            if !unset[p] && !unset[n] {
                continue;
            }
            let actual = voltage(p) - voltage(n);
            let tolerance = 1e-9 + 256. * Value::EPSILON * voltage(p).abs().max(voltage(n).abs());
            if (actual - initial).abs() > tolerance {
                let mut names = holds
                    .capacitors
                    .iter()
                    .map(|&i| caps.names[i].as_str())
                    .collect::<Vec<_>>();
                for (i, name) in circuit.voltage_sources.names.iter().enumerate() {
                    if [p, n].contains(&circuit.voltage_sources.node_pos[i])
                        || [p, n].contains(&circuit.voltage_sources.node_neg[i])
                    {
                        names.push(name);
                    }
                }
                return Err(SimulationError::Circuit(format!(
                    "Inconsistent initial voltages: {} requires {initial} V, holding {} gives {actual} V",
                    caps.names[index],
                    Self::listed(&names)
                )));
            }
        }
        Ok(())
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
        // component still unset. A differential hold preserves their summed
        // KCL regardless of which row becomes the voltage equation.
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
