//! Residual reconstruction, convergence checks, and nonlinear merit functions.

use super::solve::DcSolve;
use super::*;

impl Engine {
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn equation_abstols(&self, circuit: &CircuitData) -> Vec<(usize, Value)> {
        // Sparse branch overrides: ordinary compact-model circuits allocate
        // nothing. Gather once per residual probe, not once per matrix row.
        let mut tolerances = Vec::new();
        let mut visit = |row: usize, abstol| {
            if let Some(row) = row.checked_sub(1) {
                tolerances.push((row, abstol));
            }
        };
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices.iter() {
            device.visit_equation_abstols(self.current_abstol(), &mut visit);
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices.iter() {
            device.visit_equation_abstols(circuit.num_nodes(), self.current_abstol(), &mut visit);
        }
        #[cfg(feature = "veriloga")]
        for host in &circuit.mixed_signal_hosts {
            host.visit_equation_abstols(self.current_abstol(), &mut visit);
        }
        tolerances.sort_unstable_by_key(|&(row, _)| row);
        tolerances
    }

    /// Reconstruct the accepted DC equations both with and without the
    /// simulator's final global nodal-conditioning diagonal.
    ///
    /// This is the authoritative post-solve floating-bias check. It evaluates
    /// the installed circuit—not syntax heuristics—so generated devices,
    /// XSPICE, controlled and behavioral sources, MOS gate isolation, and
    /// dialect-specific capacitor-IC constraints all participate through
    /// their ordinary DC stamps. An authored RSHUNT remains in the physical
    /// system. A row is reported only when removing nodal GMIN moves that same
    /// electrical KCL equation from accepted to rejected, and the installed
    /// circuit then either leaves its floating component singular or conducts
    /// less at that bias than the GMIN does; reconstruction mismatch therefore
    /// cannot be misclassified as topology. Device trial state is restored
    /// after the probe.
    pub(in crate::engine) fn physical_dc_kcl_violation_nodes(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<Vec<String>, SimulationError> {
        if solution.len() != circuit.matrix_size()
            || solution.iter().any(|value| !value.is_finite())
        {
            return Err(SimulationError::Circuit(
                "accepted DC solution is incompatible with the assembled circuit".to_string(),
            ));
        }

        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        let risky = circuit.dc_nodal_floor_retained
            || (!circuit.dc_floating_component_nodes.is_empty() && !circuit.capacitors.is_empty());
        if gmin_floor == 0.0 && !risky && circuit.dc_floor_held_nodes.is_empty() {
            return Ok(Vec::new());
        }

        let snapshot = circuit.nonlinear_state_snapshot();
        let result = matrix.with_probe_values(|probe, rhs| {
            self.stamp_physical_dc_probe(circuit, probe, rhs, solution)?;
            let direct = self.requires_operating_point_correction_form(circuit);
            // The conditioning diagnostic temporarily stamps its own shunts.
            // Read the original equations first, and prefer the more specific
            // topology diagnostic when both checks would reject a candidate.
            let balance = if risky {
                self.check_physical_bias(circuit, probe, solution, rhs, direct)
            } else {
                Ok(())
            };
            let violating = self.conditioning_dependent_kcl_violation_nodes_from_probe(
                circuit, probe, rhs, solution, gmin_floor, direct,
            )?;
            if violating.is_empty() {
                balance?;
            }
            Ok(violating)
        });
        circuit.restore_nonlinear_state(snapshot);
        result
    }

    /// Both a normal bias and a final-step re-solve seed transient
    /// capacitor history. A constrained seed may only shift islands
    /// independent of the held initial conditions.
    pub(in crate::engine) fn settle_transient_charge(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &mut [Value],
        held: &[usize],
        contract: Option<AcceptedTransientOperatingPointContract>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if circuit.dc_floating_component_nodes.is_empty() || circuit.capacitors.is_empty() {
            return Ok(());
        }
        if let Some(contract) = contract {
            self.settle_bias_charge(circuit, matrix, solution, held, Some(contract), abort)
        } else {
            let limits = self.config.resource_limits;
            if let Some(rows) = circuit.capacitive_islands(matrix, held, limits, abort)? {
                if rows.coupled {
                    return Err(SimulationError::Circuit(
                        "Cannot solve a feedback-controlled capacitive island from a constrained transient seed".into()
                    ));
                }
                rows.settle_passive(circuit, solution, limits, abort)?;
            }
            Ok(())
        }
    }

    /// Couple a feedback load's actual physical equations to the charge
    /// constraints. Each Newton probe restores the same device snapshot.
    /// A rejected iterate is never observed or committed as model state.
    pub(in crate::engine) fn settle_bias_charge(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &mut [Value],
        held: &[usize],
        transient: Option<AcceptedTransientOperatingPointContract>,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let limits = self.config.resource_limits;
        let Some(rows) = circuit.capacitive_islands(matrix, held, limits, abort)? else {
            return Ok(());
        };
        if !rows.coupled {
            return rows.settle_passive(circuit, solution, limits, abort);
        }
        let direct = transient.is_none_or(|c| c.junction_gmin.is_some())
            && self.requires_operating_point_correction_form(circuit);
        // The charge constraint supplies its own reference. Do not
        // inject artificial currents into these physical KCL equations,
        // even for a very tight ABSTOL. Unrelated null modes still need
        // their own local references for the simultaneous solve.
        let mut other_holds = circuit
            .dc_floor_held_nodes
            .iter()
            .copied()
            .filter(|&row| !rows.contains_row(circuit, row))
            .collect();
        let mut candidate = solution.to_vec();
        for iteration in 0..=12 {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let snapshot = circuit.nonlinear_state_snapshot();
            std::mem::swap(&mut circuit.dc_floor_held_nodes, &mut other_holds);
            let result = matrix.with_probe_values(|probe, rhs| {
                if let Some(contract) = transient {
                    self.stamp_transient_bias_probe(circuit, probe, rhs, &candidate, 0., contract)?;
                } else {
                    self.stamp_dc_static_probe_system(circuit, probe, rhs, &candidate, 0.)?;
                }
                if iteration != 0 {
                    match self.check_physical_bias(circuit, probe, &candidate, rhs, direct) {
                        Ok(()) => return Ok(None),
                        Err(error) if iteration == 12 => return Err(error),
                        Err(SimulationError::Circuit(_)) => (),
                        Err(error) => return Err(error),
                    }
                }
                rows.solve_coupled(probe, rhs, &candidate, direct, limits, abort)
                    .map(Some)
            });
            std::mem::swap(&mut circuit.dc_floor_held_nodes, &mut other_holds);
            circuit.restore_nonlinear_state(snapshot);
            match result? {
                Some(next) => candidate = next,
                None => {
                    solution.copy_from_slice(&candidate);
                    return Ok(());
                }
            }
        }
        unreachable!("last iteration returns the physical residual diagnostic")
    }

    fn stamp_transient_bias_probe(
        &self,
        circuit: &mut CircuitData,
        probe: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        contract: AcceptedTransientOperatingPointContract,
    ) -> Result<(), SimulationError> {
        if let Some(junction_gmin) = contract.junction_gmin {
            if !junction_gmin.is_finite() || junction_gmin < 0.0 {
                return Err(SimulationError::Circuit(
                    "accepted transient operating-point contract has an invalid junction GMIN"
                        .to_string(),
                ));
            }
            circuit.refresh_jiles_atherton_inductances(solution);
            let currents = match contract.linear_system {
                TransientOperatingPointLinearSystem::IdealInductorShorts => {
                    Self::stamp_transient_operating_point_linear(
                        circuit, probe, rhs, time, 0.0, false,
                    )
                }
                TransientOperatingPointLinearSystem::CurrentSeededInductors => {
                    Self::stamp_transient_current_seed_linear(circuit, probe, rhs, time, 0.0, false)
                }
            };
            let mut correction_rhs = Vec::new();
            self.try_stamp_operating_point_newton_system(
                circuit,
                probe,
                (rhs, currents),
                OperatingPointProbe {
                    solution,
                    time,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
                true,
                &mut correction_rhs,
            )?;
        } else {
            Self::stamp_linear_transient_operating_point_system(
                circuit,
                probe,
                rhs,
                time,
                0.0,
                contract.linear_system,
            )?;
        }

        Ok(())
    }

    /// Audit the exact t=0 transient operating-point equation family that
    /// accepted `solution`. Recovery seeds have no accepted contract and are
    /// intentionally never routed here.
    pub(in crate::engine) fn physical_transient_operating_point_kcl_violation_nodes(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        time: Value,
        contract: AcceptedTransientOperatingPointContract,
    ) -> Result<Vec<String>, SimulationError> {
        if solution.len() != circuit.matrix_size()
            || solution.iter().any(|value| !value.is_finite())
        {
            return Err(SimulationError::Circuit(
                "accepted transient operating-point solution is incompatible with the assembled circuit"
                    .to_string(),
            ));
        }
        if !contract.nodal_gmin.is_finite() || contract.nodal_gmin < 0.0 {
            return Err(SimulationError::Circuit(
                "accepted transient operating-point contract has an invalid nodal GMIN".to_string(),
            ));
        }
        // A node held alone through GMIN is conditioned as the floor would
        // condition it: the physical system leaves its hold out, so a
        // current the hold alone balances is found here.
        if contract.nodal_gmin == 0.0
            && circuit.dc_floor_held_nodes.is_empty()
            && (circuit.dc_floating_component_nodes.is_empty() || circuit.capacitors.is_empty())
        {
            return Ok(Vec::new());
        }
        let held_nodes = std::mem::take(&mut circuit.dc_floor_held_nodes);

        let snapshot = circuit.nonlinear_state_snapshot();
        let result = matrix.with_probe_values(|probe, rhs| {
            self.stamp_transient_bias_probe(circuit, probe, rhs, solution, time, contract)?;
            let direct = contract.junction_gmin.is_some()
                && self.requires_operating_point_correction_form(circuit);
            let balance = if !circuit.dc_floating_component_nodes.is_empty()
                && !circuit.capacitors.is_empty()
            {
                self.check_physical_bias(circuit, probe, solution, rhs, direct)
            } else {
                Ok(())
            };
            circuit.dc_floor_held_nodes.clone_from(&held_nodes);
            let violating = self.conditioning_dependent_kcl_violation_nodes_from_probe(
                circuit,
                probe,
                rhs,
                solution,
                contract.nodal_gmin,
                direct,
            )?;
            if violating.is_empty() {
                balance?;
            }
            Ok(violating)
        });
        circuit.dc_floor_held_nodes = held_nodes;
        circuit.restore_nonlinear_state(snapshot);
        result
    }

    fn conditioning_dependent_kcl_violation_nodes_from_probe(
        &self,
        circuit: &CircuitData,
        probe: &mut StaticMatrix,
        rhs: &[Value],
        solution: &[Value],
        gmin_floor: Value,
        direct: bool,
    ) -> Result<Vec<String>, SimulationError> {
        let node_count = circuit.num_nodes().min(solution.len());
        let physical =
            self.operating_point_node_residuals(circuit, probe, solution, rhs, direct)?;
        if !physical.iter().enumerate().any(|(row, &residual)| {
            residual > 1.0 && !circuit.is_non_electrical_state_matrix_index(row)
        }) {
            return Ok(Vec::new());
        }

        let mut singular_components = Vec::new();
        for (row, normalized_residual) in physical.iter().copied().enumerate() {
            if normalized_residual <= 1.0 || circuit.is_non_electrical_state_matrix_index(row) {
                continue;
            }
            let Some(component) = circuit.dc_floating_component_for_matrix_row(row) else {
                continue;
            };
            if singular_components.contains(&component) {
                continue;
            }

            let component_rows = circuit.dc_floating_component_matrix_rows(component);
            if probe
                .principal_submatrix_is_singular(&component_rows)
                .unwrap_or(false)
            {
                singular_components.push(component);
            }
        }

        let outweighed =
            Self::nodes_gmin_outweighs(circuit, probe, rhs, solution, gmin_floor, direct)?;

        Self::stamp_nodal_gmin(circuit, probe, gmin_floor);
        // Without a floor, each node held alone takes its GMIN here.
        let held_gmin = if gmin_floor == 0.0 {
            circuit.settled_node_gmin
        } else {
            0.0
        };
        let mut conditioned_rhs = Vec::new();
        let rhs = if direct {
            conditioned_rhs.extend_from_slice(rhs);
            for (row, value) in conditioned_rhs.iter_mut().take(node_count).enumerate() {
                if !circuit.is_non_electrical_state_matrix_index(row) {
                    *value -= gmin_floor * solution[row];
                }
            }
            for &row in &circuit.dc_floor_held_nodes {
                conditioned_rhs[row] -= held_gmin * solution[row];
            }
            conditioned_rhs.as_slice()
        } else {
            rhs
        };
        let conditioned =
            self.operating_point_node_residuals(circuit, probe, solution, rhs, direct)?;

        let names = circuit.node_names_sorted();
        Ok(physical
            .iter()
            .zip(conditioned.iter())
            .enumerate()
            .filter(|(row, (physical, conditioned))| {
                !circuit.is_non_electrical_state_matrix_index(*row)
                    && **physical > 1.0
                    && **conditioned <= 1.0
            })
            .filter_map(|(row, _)| {
                let left_singular = circuit
                    .dc_floating_component_for_matrix_row(row)
                    .is_some_and(|component| singular_components.contains(&component));
                if !left_singular && !outweighed.get(row).copied().unwrap_or(false) {
                    return None;
                }
                let name = names
                    .get(row)
                    .map(|name| name.to_ascii_uppercase())
                    .unwrap_or_else(|| format!("<node #{}>", row + 1));
                Some(name)
            })
            .collect())
    }

    /// The nodes whose accepted voltage rests on GMIN because the installed
    /// circuit conducts less there than the GMIN does.
    ///
    /// `probe` holds the physical Jacobian at the accepted bias, before any
    /// GMIN. One Newton step of the circuit that takes only a thousandth of
    /// the GMIN moves a node of conductance `g` by about `gmin / g` of its
    /// own voltage: hardly at all where the circuit sets the voltage, and by
    /// more than all of it where GMIN does. The thousandth keeps the step
    /// defined where a node conducts nothing at all, such as an unloaded
    /// capacitor's, whose balanced row does not move.
    fn nodes_gmin_outweighs(
        circuit: &CircuitData,
        probe: &StaticMatrix,
        rhs: &[Value],
        solution: &[Value],
        gmin_floor: Value,
        direct: bool,
    ) -> Result<Vec<bool>, SolverError> {
        let gmin = if gmin_floor > 0.0 {
            gmin_floor
        } else {
            circuit.settled_node_gmin
        };
        if gmin == 0.0 {
            return Ok(Vec::new());
        }
        let residual = if direct {
            rhs.to_vec()
        } else {
            probe.residual_vector(solution, rhs)?
        };
        let nodes: Vec<usize> = (0..circuit.num_nodes().min(solution.len()))
            .filter(|&row| !circuit.is_non_electrical_state_matrix_index(row))
            .collect();
        let step = probe.solve_in_a_copy_with_diagonal(&nodes, 1.0e-3 * gmin, &residual);
        let Ok(step) = step else {
            return Ok(Vec::new());
        };
        Ok(step
            .iter()
            .zip(solution)
            .map(|(step, value)| !step.is_finite() || (*value != 0.0 && step.abs() >= value.abs()))
            .collect())
    }

    /// Name the KCL equations a Newton abort left worst-violated.
    ///
    /// Uses the loop's scaled residual: directly evaluated currents for a
    /// correction solve, or the last affine linearization otherwise.
    ///
    /// Rows at or past `num_nodes` are branch-current constraints, not
    /// nodes, and non-electrical state rows are not KCL at all; neither is
    /// something an author can look at on a schematic, so neither is named.
    /// Returns the ranked sites and how many further rows exceeded tolerance
    /// without being named.
    pub(in crate::engine::convergence) fn newton_failure_sites(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        direct: bool,
    ) -> (Vec<ConvergenceSite>, usize) {
        let node_rows = circuit.num_nodes().min(solution.len()).min(rhs.len());
        if node_rows == 0 {
            return (Vec::new(), 0);
        }
        let Ok(residuals) =
            self.operating_point_node_residuals(circuit, matrix, solution, rhs, direct)
        else {
            // A failure to reconstruct the residual is not evidence about the
            // circuit. Say nothing rather than name a row on a guess.
            return (Vec::new(), 0);
        };

        let mut ranked: Vec<(usize, Value)> = residuals
            .iter()
            .copied()
            .enumerate()
            .filter(|(row, residual)| {
                residual.is_finite() && !circuit.is_non_electrical_state_matrix_index(*row)
            })
            .collect();
        ranked.sort_by(|left, right| right.1.total_cmp(&left.1));

        let violating = ranked
            .iter()
            .take_while(|(_, residual)| *residual > 1.0)
            .count();
        // When nothing exceeds tolerance the residual is not what failed —
        // the device or update tests are. Naming the single worst row still
        // points at the busiest equation instead of at nothing.
        let named = violating
            .max(1)
            .min(ranked.len())
            .min(ConvergenceDiagnostic::MAX_NAMED_SITES);

        let names = circuit.node_names_sorted();
        let sites = ranked[..named]
            .iter()
            .map(|&(row, residual)| ConvergenceSite {
                name: match names.get(row) {
                    Some(name) => name.clone(),
                    None => format!("#{}", row + 1),
                },
                kind: ConvergenceSiteKind::Node,
                residual: Some(residual),
            })
            .collect();
        (sites, violating.saturating_sub(named))
    }

    /// Refuse a Newton abort, carrying the rows it left unconverged.
    pub(in crate::engine::convergence) fn newton_non_convergence_error(
        &self,
        failure: (Vec<ConvergenceSite>, usize),
        iterations: usize,
    ) -> SimulationError {
        let (sites, elided_sites) = failure;
        let error = SimulationError::ConvergenceFailed(iterations);
        if !sites.is_empty() {
            let diagnostic = ConvergenceDiagnostic {
                class: ConvergenceFailureClass::NewtonNonConvergence,
                sites,
                elided_sites,
                // The key is the error's own rendering, taken from the error
                // rather than re-spelled, so the two cannot drift apart.
                failure_message: error.to_string(),
            };
            self.record_convergence(|quality| quality.record_failure_diagnostic(diagnostic));
        }
        error
    }

    fn nonlinear_probe_residual_converged(
        &self,
        circuit: &CircuitData,
        probe: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
    ) -> bool {
        if !self.nature_kcl_converged(circuit, probe, solution, rhs, false) {
            return false;
        }
        if self.config.resolved_numerical_policy().nonlinear == crate::config::NonlinearPolicy::Xyce
        {
            // Xyce 7.10's DC NOX status test accepts the candidate when
            // the unscaled infinity norm of F=A*x-b is below RHSTOL
            // (1e-6 by default). It deliberately does not require the
            // stricter fixed-point polish used by native RSpice. That norm
            // cannot see a solve that lost its digits, so the solve that made
            // the candidate must have settled.
            probe
                .raw_residual_inf_norm(solution, rhs)
                .is_ok_and(|norm| norm.is_finite() && norm < 1.0e-6)
                && self.newton_solve_settled(circuit, probe, solution)
        } else {
            self.residual_probe_fixed_point_converged(circuit, probe, solution, rhs)
        }
    }

    fn operating_point_rounding_point<'a>(
        circuit: &CircuitData,
        solution: &'a [Value],
    ) -> std::borrow::Cow<'a, [Value]> {
        // Only thermal and delay states lose the J*x rounding floor. Most
        // transient residual checks can use the electrical solution in place.
        let mut point = std::borrow::Cow::Borrowed(solution);
        for &node in &circuit.non_electrical_state_nodes {
            if (1..=solution.len()).contains(&node) {
                point.to_mut()[node - 1] = 0.0;
            }
        }
        point
    }

    /// Check the complete installed system after a risky bias correction.
    /// Unlike a topology diagnostic this also catches a broken voltage
    /// constraint or a KCL error unrelated to the numerical shunt.
    fn check_physical_bias(
        &self,
        circuit: &CircuitData,
        probe: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        direct: bool,
    ) -> Result<(), SimulationError> {
        let rows = if direct {
            probe.scaled_explicit_residual_norms_by_row_prefix(
                rhs,
                &Self::operating_point_rounding_point(circuit, solution),
                self.residual_reltol(),
                solution.len(),
                self.direct_row_abstol(circuit),
            )?
        } else {
            probe.scaled_residual_norms_by_row_prefix(
                solution,
                rhs,
                self.residual_reltol(),
                solution.len(),
                self.direct_row_abstol(circuit),
            )?
        };
        let worst = rows
            .into_iter()
            .enumerate()
            .filter(|(row, norm)| {
                (!norm.is_finite() || *norm > 1.)
                    && !circuit.is_non_electrical_state_matrix_index(*row)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let Some((row, norm)) = worst else {
            return Ok(());
        };
        let residual = if direct {
            rhs[row]
        } else {
            probe.residual_vector(solution, rhs)?[row]
        };
        let (kind, name) = if row < circuit.num_nodes() {
            ("KCL at node", circuit.node_names_sorted().get(row).cloned())
        } else {
            (
                "constraint at branch",
                circuit
                    .branch_names_sorted()
                    .get(row - circuit.num_nodes())
                    .cloned(),
            )
        };
        let action = if circuit.dc_nodal_floor_retained {
            "global nodal GMIN fallback"
        } else {
            "capacitive island settlement"
        };
        Err(SimulationError::Circuit(format!(
            "Physical operating-point {kind} {} failed after {action}: residual {residual:e}, tolerance {:e} (scaled residual {norm:e})",
            name.unwrap_or_else(|| format!("#{}", row + 1)),
            residual.abs() / norm
        )))
    }

    fn operating_point_node_residuals(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        direct: bool,
    ) -> Result<Vec<Value>, SolverError> {
        let node_count = circuit.num_nodes().min(solution.len());
        if direct {
            matrix.scaled_explicit_residual_norms_by_row_prefix(
                rhs,
                &Self::operating_point_rounding_point(circuit, solution),
                self.residual_reltol(),
                node_count,
                |_| self.current_abstol(),
            )
        } else {
            matrix.scaled_residual_norms_by_row_prefix(
                solution,
                rhs,
                self.residual_reltol(),
                node_count,
                |_| self.current_abstol(),
            )
        }
    }

    /// Absolute tolerance of each matrix row in its own physical quantity:
    /// amperes on KCL rows, volts on branch constraints, and an indirect
    /// equation's declared tolerance.
    fn direct_row_abstol<'a>(&'a self, circuit: &'a CircuitData) -> impl Fn(usize) -> Value + 'a {
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let equation_abstols = self.equation_abstols(circuit);
        move |row| {
            #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
            if let Ok(index) = equation_abstols.binary_search_by_key(&row, |&(row, _)| row) {
                return equation_abstols[index].1;
            }
            if row < circuit.num_nodes() {
                self.current_abstol()
            } else {
                self.voltage_abstol()
            }
        }
    }

    pub(in crate::engine) fn direct_operating_point_residual_norm(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        solution: &[Value],
        correction_rhs: &[Value],
    ) -> Option<Value> {
        let rounding_point = Self::operating_point_rounding_point(circuit, solution);
        matrix
            .scaled_explicit_residual_inf_norm_by_row(
                correction_rhs,
                &rounding_point,
                self.residual_reltol(),
                self.direct_row_abstol(circuit),
            )
            .ok()
            .filter(|norm| norm.is_finite())
    }

    /// Norm of a transient direct correction against the SPICE per-row
    /// criterion `|r_i| <= RELTOL * (row current scale) + ABSTOL`.
    ///
    /// `correction` is `b - A*x` of the transient system stamped as
    /// (`matrix`, `rhs`) at `solution`, assembled directly so the capacitor
    /// and promoted-BJT currents are not recovered from large affine
    /// products. The row scale is the one the affine form's residual test
    /// uses for the same system, `max(|A*x|, |b|)`, so the two forms accept
    /// the same candidates and differ only in how exactly they measure the
    /// residual. [`Self::direct_operating_point_residual_norm`] instead holds
    /// every row to `ABSTOL` plus a rounding floor, however large the
    /// currents through it.
    pub(in crate::engine) fn direct_transient_residual_norm(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        correction: &[Value],
    ) -> Option<Value> {
        let rounding_point = Self::operating_point_rounding_point(circuit, solution);
        matrix
            .scaled_direct_residual_inf_norm_by_row(
                correction,
                solution,
                &rounding_point,
                rhs,
                self.residual_reltol(),
                self.direct_row_abstol(circuit),
            )
            .ok()
            .filter(|norm| norm.is_finite())
    }

    /// [`Self::direct_transient_residual_norm`] with `floors[row]` added to
    /// each row's absolute tolerance: the rounding the behavioral source
    /// values stamped into the row carry
    /// ([`BehavioralSources::add_rounding_floors`](crate::device::behavioral::BehavioralSources::add_rounding_floors)).
    pub(in crate::engine) fn direct_transient_residual_norm_with_floors(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        correction: &[Value],
        floors: &[Value],
    ) -> Option<Value> {
        let rounding_point = Self::operating_point_rounding_point(circuit, solution);
        let abstol = self.direct_row_abstol(circuit);
        matrix
            .scaled_direct_residual_inf_norm_by_row(
                correction,
                solution,
                &rounding_point,
                rhs,
                self.residual_reltol(),
                |row| abstol(row) + floors.get(row).copied().unwrap_or(0.0),
            )
            .ok()
            .filter(|norm| norm.is_finite())
    }

    pub(in crate::engine::convergence) fn direct_probe_correction_converged(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        correction_rhs: &[Value],
    ) -> bool {
        if !self.nature_kcl_converged(circuit, matrix, solution, correction_rhs, true) {
            return false;
        }
        if self.config.resolved_numerical_policy().nonlinear == crate::config::NonlinearPolicy::Xyce
        {
            return correction_rhs
                .iter()
                .all(|value| value.is_finite() && value.abs() < 1e-6)
                && self.newton_solve_settled(circuit, matrix, solution);
        }
        if !self
            .direct_operating_point_residual_norm(circuit, matrix, solution, correction_rhs)
            .is_some_and(|norm| norm <= 1.0)
        {
            return false;
        }
        let mut next = Vec::with_capacity(solution.len());
        let floors = Self::dc_solve_denominator_floors(circuit, solution.len());
        if Self::solve_direct_dc_correction(
            matrix,
            correction_rhs,
            floors.as_deref(),
            solution,
            &mut next,
            DcSolve::Certified,
        )
        .is_err()
            || !self.newton_solve_settled(circuit, matrix, &next)
        {
            return false;
        }
        self.nature_update_converged(circuit, solution, &next)
            && next
                .iter()
                .zip(solution)
                .take(circuit.num_nodes())
                .all(|(new, old)| (new - old).abs() <= self.voltage_abstol())
    }

    /// The nodal floor the operating point was solved at: none while the
    /// solve without the floor has not failed on this circuit
    /// ([`Self::tries_zero_dc_nodal_floor`]), the floor otherwise. The polish
    /// and the operating-point tangents assemble the system at it, so both
    /// are of the circuit the operating point solved.
    pub(in crate::engine) fn dc_operating_point_nodal_floor(&self, circuit: &CircuitData) -> Value {
        if self.tries_zero_dc_nodal_floor(circuit) {
            0.0
        } else {
            self.dc_nodal_gmin_floor(circuit)
        }
    }

    pub(in crate::engine) fn dc_static_probe_polished_solution(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Option<Vec<Value>> {
        if self.config.resolved_numerical_policy().nonlinear == crate::config::NonlinearPolicy::Xyce
        {
            // The Xyce NOX contract returns the iterate accepted by its
            // weighted-update and RHSTOL status tests.  Advancing that iterate
            // through RSpice's native fixed-point polish changes observable DC
            // results even though the Xyce solve has already converged.  Keep
            // native polishing for the other solvers, where it is part of
            // RSpice's higher-accuracy result contract.
            return None;
        }
        let size = circuit.matrix_size();
        if solution.len() != size || solution.iter().any(|value| !value.is_finite()) {
            return None;
        }

        let snapshot = circuit.nonlinear_state_snapshot();
        let node_count = circuit.num_nodes().min(size);
        let mut polished_solution = None;
        // The polish is one more solve of the system the operating point
        // was solved as. At the floor it was a different circuit's system,
        // whose answer the voltage test below accepts whenever it lies
        // within the tolerance, which moved every node only leakage holds
        // back to the floor.
        let gmin_floor = self.dc_operating_point_nodal_floor(circuit);
        let accepted = matrix.with_probe_values(|probe, rhs| {
            if self
                .stamp_dc_static_probe_system(circuit, probe, rhs, solution, gmin_floor)
                .is_err()
            {
                return false;
            }
            let denominator_floors = Self::dc_solve_denominator_floors(circuit, rhs.len());
            let mut next_solution = Vec::with_capacity(rhs.len());
            let result = if self.requires_operating_point_correction_form(circuit) {
                Self::solve_direct_dc_correction(
                    probe,
                    rhs,
                    denominator_floors.as_deref(),
                    solution,
                    &mut next_solution,
                    DcSolve::Certified,
                )
            } else {
                Self::solve_dc_linearization_system(
                    probe,
                    rhs,
                    denominator_floors.as_deref(),
                    &mut next_solution,
                    DcSolve::Certified,
                )
            };
            if result.is_err() {
                return false;
            }
            if next_solution.iter().any(|value| !value.is_finite()) {
                return false;
            }

            let checked_nodes = node_count.min(next_solution.len());
            let voltage_abstol = self.voltage_abstol();
            let nodes_fixed = solution[..checked_nodes]
                .iter()
                .zip(next_solution[..checked_nodes].iter())
                .all(|(current, next)| (next - current).abs() <= voltage_abstol);
            if nodes_fixed {
                polished_solution = Some(next_solution);
            }
            nodes_fixed
        });
        circuit.restore_nonlinear_state(snapshot);

        if accepted { polished_solution } else { None }
    }

    /// Assemble the operating-point Newton system at `solution` into a probe
    /// matrix: the nodal floor `gmin_floor`, the linear DC stamps, and every
    /// device linearized exactly at `solution` (a static probe: no junction
    /// limiting, and a mixed host's discrete state held).
    fn stamp_dc_static_probe_system(
        &self,
        circuit: &mut CircuitData,
        probe: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        gmin_floor: Value,
    ) -> Result<(), SimulationError> {
        // Assembled without the floor, the system closes a pure event net's
        // row as the solve without the floor did ([`Self::stamp_nodal_gmin`]).
        let solving_without_floor = circuit.zero_dc_nodal_floor;
        circuit.zero_dc_nodal_floor |= gmin_floor == 0.0;
        Self::stamp_nodal_gmin(circuit, probe, gmin_floor);
        circuit.zero_dc_nodal_floor = solving_without_floor;
        self.stamp_physical_dc_probe(circuit, probe, rhs, solution)
    }

    fn stamp_physical_dc_probe(
        &self,
        circuit: &mut CircuitData,
        probe: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        if circuit.has_linear_dc_current_mix() {
            circuit.stamp_linear_dc_current_mix(probe, rhs, solution)?;
            return Ok(());
        }
        let currents = circuit.stamp_dc_bias(probe, rhs, 1.);
        let mut correction_rhs = Vec::new();
        self.try_stamp_operating_point_newton_system(
            circuit,
            probe,
            (rhs, currents),
            OperatingPointProbe {
                solution,
                time: 0.0,
                analysis: crate::xspice::AnalysisType::DcOp,
                junction_gmin: self
                    .effective_device_junction_gmin(self.config.convergence_config.gmin_target),
            },
            true,
            &mut correction_rhs,
        )
    }

    /// Differentiate a converged operating point along excitation directions.
    ///
    /// A parameter that enters the DC equations only through their excitation
    /// (an independent source's DC value) moves the solution along
    /// `J(x*)^-1 d`, where `d` is the excitation's derivative with respect to
    /// it and `J(x*)` the Jacobian of the equations the operating point
    /// solved, at the nodal floor it solved them at, assembled at `solution`
    /// exactly as the fixed-point polish assembles it. That tangent is exact:
    /// no re-solve is involved, so it carries none of a perturbed operating
    /// point's convergence error, which on a high-gain loop exceeds the
    /// response a finite difference measures.
    /// The observer can read each direction against that exact Jacobian
    /// before the circuit's operating-point state is restored.
    pub(in crate::engine) fn dc_operating_point_tangents<T>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        directions: &[Vec<Value>],
        mut observe: impl FnMut(usize, &StaticMatrix, Vec<Value>) -> T,
    ) -> Result<Vec<T>, SimulationError> {
        let size = circuit.matrix_size();
        if solution.len() != size
            || solution.iter().any(|value| !value.is_finite())
            || directions.iter().any(|direction| direction.len() != size)
        {
            return Err(SimulationError::Circuit(format!(
                "operating-point tangent needs a finite solution and directions of the {size} unknown(s)"
            )));
        }
        let snapshot = circuit.nonlinear_state_snapshot();
        // Newton's own matrix holds a transistor's base resistance; the
        // tangent has to follow it.
        let held: Vec<bool> = (circuit.bjts.devices.iter_mut())
            .map(|bjt| bjt.follow_base_resistance(true))
            .collect();
        let tangents = matrix.with_probe_values(|probe, rhs| {
            let gmin_floor = self.dc_operating_point_nodal_floor(circuit);
            self.stamp_dc_static_probe_system(circuit, probe, rhs, solution, gmin_floor)?;
            // MOS2, MOS3 and MOS9 retain approximate channel derivatives in
            // Newton and AC. Correct the DC matrix once for all directions.
            circuit.with_dc_terminal_drives(solution, |held| {
                held.mosfets.devices.iter().try_for_each(|mos| {
                    mos.stamp_dc_channel_correction(solution, |row, col, v| probe.add(row, col, v))
                        .map_err(SimulationError::Circuit)
                })
            })?;
            let denominator_floors = Self::dc_solve_denominator_floors(circuit, size);
            directions
                .iter()
                .enumerate()
                .map(|(index, direction)| {
                    let mut tangent = Vec::with_capacity(size);
                    Self::solve_dc_linearization_system(
                        probe,
                        direction,
                        denominator_floors.as_deref(),
                        &mut tangent,
                        DcSolve::Certified,
                    )?;
                    if tangent.iter().any(|value| !value.is_finite()) {
                        return Err(SimulationError::Circuit(
                            "operating-point tangent is not finite".to_owned(),
                        ));
                    }
                    Ok(observe(index, probe, tangent))
                })
                .collect::<Result<Vec<_>, SimulationError>>()
        });
        for (bjt, held) in circuit.bjts.devices.iter_mut().zip(held) {
            bjt.follow_base_resistance(held);
        }
        circuit.restore_nonlinear_state(snapshot);
        tangents
    }

    /// The operating-point equations' residual `b - J x` at `at`, assembled
    /// as [`Self::dc_operating_point_tangents`] assembles `J`: the static
    /// probe (no junction limiting, a mixed host's discrete state held), the
    /// residual accumulated in double-double.
    ///
    /// Two circuits that differ only in one parameter value, assembled at the
    /// same `at`, differ in this residual by that parameter's direct effect on
    /// the equations and by nothing else: no Newton iteration is involved, so
    /// the difference carries none of a re-solved operating point's
    /// convergence error. The circuit's operating-point state is left as it
    /// was.
    pub(in crate::engine) fn dc_operating_point_residual(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        at: &[Value],
        offsets: &[(usize, Value)],
        gmin_floor: Value,
    ) -> Result<Vec<Value>, SimulationError> {
        let size = circuit.matrix_size();
        if at.len() != size || at.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "operating-point residual needs a finite point of the {size} unknown(s)"
            )));
        }
        let snapshot = circuit.nonlinear_state_snapshot();
        let residual: Result<Vec<Value>, SimulationError> =
            matrix.with_probe_values(|probe, rhs| {
                self.stamp_dc_static_probe_system(circuit, probe, rhs, at, gmin_floor)?;
                // Correction coordinates already hold `b - J x` in the RHS.
                let mut residual = if self.requires_operating_point_correction_form(circuit) {
                    rhs.to_vec()
                } else {
                    let mut values = Vec::with_capacity(size);
                    probe
                        .correction_rhs_into(rhs, at, &mut values)
                        .map_err(SimulationError::Solver)?;
                    values
                };
                // At a fixed point x = at + offsets, the residual is
                // b - J at - J offsets, in either assembly convention.
                for &(column, offset) in offsets {
                    for (row, slope) in probe
                        .column_entries(column)
                        .map_err(SimulationError::Solver)?
                    {
                        residual[row] = (-slope).mul_add(offset, residual[row]);
                    }
                }
                Ok(residual)
            });
        circuit.restore_nonlinear_state(snapshot);
        let residual = residual?;
        if residual.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "operating-point residual is not finite".to_owned(),
            ));
        }
        Ok(residual)
    }

    pub(in crate::engine::convergence) fn residual_probe_fixed_point_converged(
        &self,
        circuit: &CircuitData,
        probe: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
    ) -> bool {
        if !self.residual_convergence_met(circuit, probe, solution, rhs) {
            return false;
        }

        let denominator_floors = Self::dc_solve_denominator_floors(circuit, rhs.len());
        let mut next_solution = Vec::with_capacity(rhs.len());
        if Self::solve_dc_linearization_system(
            probe,
            rhs,
            denominator_floors.as_deref(),
            &mut next_solution,
            DcSolve::Certified,
        )
        .is_err()
        {
            return false;
        }
        if !self.newton_solve_settled(circuit, probe, &next_solution) {
            return false;
        }
        let node_count = circuit
            .num_nodes()
            .min(solution.len())
            .min(next_solution.len());
        // The next Newton correction must pass the node test an iterate
        // passes (niconv.c: reltol * max(|old|, |new|) + vntol). An absolute
        // vntol bound never closes on a node that only gmin and reverse
        // junctions hold near a rail: its correction keeps jittering by tens
        // of microvolts at 5 V, a hundredth of the node test's tolerance.
        let fixed_point_converged = Self::check_voltage_convergence_with_tolerances(
            &solution[..node_count],
            &next_solution[..node_count],
            self.voltage_abstol(),
            self.voltage_reltol(),
        );
        self.nature_update_converged(circuit, solution, &next_solution)
            && (fixed_point_converged || circuit.has_jfet_gate_generation_branches())
    }

    /// Whether the last linear solve of `matrix` knows the node voltages to
    /// the node test an iterate passes.
    ///
    /// Newton's own tests cannot tell: a solve that stopped short of its
    /// answer stops at the same place every time, which reads as a fixed
    /// point, and its residual is lost in the rounding of the large terms.
    /// After a refusal the matrix answers such a solve in extended precision,
    /// where the system is small enough for that. An answer refined from
    /// rounded sums is only refused: the next one says whether that settles.
    #[inline]
    pub(in crate::engine) fn newton_solve_settled(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> bool {
        (!matrix.refined_from_rounded_sums() && matrix.unsettled_correction().is_none())
            || self.unsettled_solve_serves(circuit, matrix, solution)
    }

    /// [`Self::newton_solve_settled`] of a solve that may not have.
    #[cold]
    fn unsettled_solve_serves(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> bool {
        if matrix.refined_from_rounded_sums() {
            log::debug!("Refused an iterate that was refined from rounded sums");
            return false;
        }
        let Some(correction) = matrix.unsettled_correction() else {
            return true;
        };
        let (reltol, abstol) = (self.voltage_reltol(), self.voltage_abstol());
        let settled = (correction.iter().zip(solution))
            .take(circuit.num_nodes())
            .all(|(correction, value)| *correction <= reltol * value.abs() + abstol);
        if !settled {
            log::debug!(
                "Refused an iterate whose linear solve still moved by more than the node voltage tolerance"
            );
            matrix.extend_unsettled_solves();
        }
        settled
    }

    #[inline]
    pub(crate) fn residual_inf_norm(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
    ) -> Option<Value> {
        let node_rows = circuit.num_nodes().min(rhs.len());
        let current_abstol = self.current_abstol();
        let voltage_abstol = self.voltage_abstol();
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let equation_abstols = self.equation_abstols(circuit);
        // Ordinary MNA rows are KCL equations followed by voltage constraints.
        // Indirect equations retain the physical quantity of their left side.
        matrix
            .scaled_residual_inf_norm_by_row(solution, rhs, self.residual_reltol(), |row| {
                #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
                if let Ok(index) = equation_abstols.binary_search_by_key(&row, |&(row, _)| row) {
                    return equation_abstols[index].1;
                }
                if row < node_rows {
                    current_abstol
                } else {
                    voltage_abstol
                }
            })
            .ok()
            .filter(|norm| norm.is_finite())
    }

    /// [`Self::residual_inf_norm`] with `floors[row]` added to each row's
    /// absolute tolerance, as in
    /// [`Self::direct_transient_residual_norm_with_floors`].
    pub(in crate::engine) fn residual_inf_norm_with_floors(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        floors: &[Value],
    ) -> Option<Value> {
        let abstol = self.direct_row_abstol(circuit);
        matrix
            .scaled_residual_inf_norm_by_row(solution, rhs, self.residual_reltol(), |row| {
                abstol(row) + floors.get(row).copied().unwrap_or(0.0)
            })
            .ok()
            .filter(|norm| norm.is_finite())
    }

    #[inline]
    pub(crate) fn residual_convergence_met(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
    ) -> bool {
        match self.residual_inf_norm(circuit, matrix, solution, rhs) {
            Some(norm) => norm <= 1.0,
            None => false,
        }
    }

    /// Bring the solution of a Newton iteration's system `matrix` x = `rhs`
    /// within the residual test's own row tolerances, by refining it on the
    /// same factors.
    ///
    /// A solve is certified to `64 (n + 1)` ulps of a row's terms, `n` its
    /// entries, and the residual test allows a row 256 ulps and its absolute
    /// tolerance, so a row of many entries can pass the first and fail the
    /// second. A supply node fed through ammeters is one: its terms are the
    /// branch currents, 7 A, but each current comes out of a row that holds
    /// 11 V across 2 mohm, 5 kA, and carries that row's rounding, 1 pA. The
    /// next iteration solves the same system and rounds the same way, so
    /// Newton stood on the answer and was refused until it gave up.
    ///
    /// The Newton loops ask for this only after the residual test refused an
    /// iterate that every other test accepted. The tolerances stay as they
    /// are: the refined iterate meets them or is refused like any other. A
    /// solution that already meets them is left alone, and so is one that a
    /// step does not bring at least halfway closer. Factors that did not
    /// settle their own answer are not asked for a correction: solving for it
    /// would replace what the matrix reports of that answer. A correction that
    /// did not settle is not used.
    pub(in crate::engine) fn refine_newton_solution(
        &self,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) {
        const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
        // Xyce's tests hold the raw residual to its RHSTOL, never to a row.
        if self.config.resolved_numerical_policy().nonlinear == crate::config::NonlinearPolicy::Xyce
            || matrix.unsettled_correction().is_some()
            || matrix.refined_from_rounded_sums()
        {
            return;
        }
        let mut residual = Vec::new();
        let mut correction = Vec::new();
        let Some(mut norm) = self.residual_inf_norm(circuit, matrix, solution, rhs) else {
            return;
        };
        while norm > 1.0 {
            if matrix
                .correction_rhs_into(rhs, solution, &mut residual)
                .and_then(|()| matrix.solve_newton_into(&residual, &mut correction))
                .is_err()
                || matrix.unsettled_correction().is_some()
            {
                return;
            }
            let refined: Vec<Value> = solution
                .iter()
                .zip(&correction)
                .map(|(value, correction)| value + correction)
                .collect();
            match self.residual_inf_norm(circuit, matrix, &refined, rhs) {
                Some(next) if next <= MIN_IMPROVEMENT_FACTOR * norm => {
                    *solution = refined;
                    norm = next;
                }
                _ => return,
            }
        }
    }

    pub(in crate::engine::convergence) fn nonlinear_residual_converged_with_linear_stamp_for_operating_point<
        F,
    >(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        probe: OperatingPointProbe<'_>,
        mut linear_stamp: F,
    ) -> bool
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        let OperatingPointProbe {
            solution,
            time,
            analysis,
            junction_gmin,
        } = probe;
        let size = circuit.matrix_size();
        if solution.len() != size || solution.iter().any(|v| !v.is_finite()) {
            return false;
        }

        let snapshot = circuit.nonlinear_state_snapshot();
        let converged = matrix.with_probe_values(|probe, rhs| {
            let currents = linear_stamp(circuit, probe, rhs);
            let mut correction_rhs = Vec::new();
            if self
                .try_stamp_operating_point_newton_system(
                    circuit,
                    probe,
                    (rhs, currents),
                    OperatingPointProbe {
                        solution,
                        time,
                        analysis,
                        junction_gmin,
                    },
                    true,
                    &mut correction_rhs,
                )
                .is_err()
            {
                return false;
            }
            if self.requires_operating_point_correction_form(circuit) {
                self.direct_probe_correction_converged(circuit, probe, solution, rhs)
            } else {
                self.nonlinear_probe_residual_converged(circuit, probe, solution, rhs)
            }
        });
        circuit.restore_nonlinear_state(snapshot);
        converged
    }

    pub(in crate::engine::convergence) fn try_nonlinear_residual_converged_with_linear_stamp_and_junction_gmin<
        F,
    >(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        junction_gmin: Value,
        mut linear_stamp: F,
    ) -> Result<bool, SimulationError>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        let size = circuit.matrix_size();
        if solution.len() != size || solution.iter().any(|v| !v.is_finite()) {
            return Ok(false);
        }

        let snapshot = circuit.nonlinear_state_snapshot();
        let mut stamp_error = None;
        let converged = matrix.with_probe_values(|probe, rhs| {
            let currents = linear_stamp(circuit, probe, rhs);
            let mut correction_rhs = Vec::new();
            if let Err(err) = self.try_stamp_operating_point_newton_system(
                circuit,
                probe,
                (rhs, currents),
                OperatingPointProbe {
                    solution,
                    time: 0.0,
                    analysis: crate::xspice::AnalysisType::DcOp,
                    junction_gmin,
                },
                true,
                &mut correction_rhs,
            ) {
                stamp_error = Some(err);
                return false;
            }
            if self.requires_operating_point_correction_form(circuit) {
                self.direct_probe_correction_converged(circuit, probe, solution, rhs)
            } else {
                self.nonlinear_probe_residual_converged(circuit, probe, solution, rhs)
            }
        });
        circuit.restore_nonlinear_state(snapshot);
        if let Some(err) = stamp_error {
            return Err(err);
        }
        Ok(converged)
    }

    pub(in crate::engine::convergence) fn try_nonlinear_residual_converged(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<bool, SimulationError> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.try_nonlinear_residual_converged_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target),
            |circuit, matrix, rhs| {
                Self::stamp_nodal_gmin(circuit, matrix, gmin_floor);
                circuit.stamp_dc_bias(matrix, rhs, 1.)
            },
        )
    }

    /// The source-scaled residual check with a nodal GMIN stage `nodal_gmin`,
    /// at or above the floor, on every node.
    pub(in crate::engine::convergence) fn try_nonlinear_residual_converged_scaled_at_nodal_gmin(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        source_scale: Value,
        nodal_gmin: Value,
    ) -> Result<bool, SimulationError> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.try_nonlinear_residual_converged_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target),
            |circuit, matrix, rhs| {
                Self::stamp_nodal_gmin_stage(circuit, matrix, nodal_gmin, gmin_floor);
                circuit.stamp_dc_bias(matrix, rhs, source_scale)
            },
        )
    }

    pub(in crate::engine::convergence) fn try_nonlinear_residual_converged_at_gmin_stage(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        stage: GminStage,
    ) -> Result<bool, SimulationError> {
        let floor = self.dc_nodal_gmin_floor(circuit);
        self.try_nonlinear_residual_converged_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            stage.junction,
            |circuit, matrix, rhs| {
                Self::stamp_nodal_gmin_stage(circuit, matrix, stage.nodal, floor);
                circuit.stamp_dc_bias(matrix, rhs, 1.)
            },
        )
    }

    pub(in crate::engine::convergence) fn try_nonlinear_residual_converged_with_pseudo_transient(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        anchor_solution: &[Value],
        pseudo_conductance: Value,
    ) -> Result<bool, SimulationError> {
        self.try_nonlinear_residual_converged_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target),
            |circuit, matrix, rhs| {
                Self::stamp_pseudo_transient_anchor(
                    circuit,
                    matrix,
                    rhs,
                    anchor_solution,
                    pseudo_conductance,
                );
                Self::stamp_node_conditioning_diagonal(circuit, matrix, rhs.len(), 1e-12);
                circuit.stamp_dc_bias(matrix, rhs, 1.)
            },
        )
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_with_linear_stamp<F>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        linear_stamp: F,
    ) -> Option<Value>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        let junction_gmin =
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
        self.nonlinear_merit_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            junction_gmin,
            linear_stamp,
        )
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_with_linear_stamp_and_junction_gmin<F>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        junction_gmin: Value,
        linear_stamp: F,
    ) -> Option<Value>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        self.nonlinear_merit_with_linear_stamp_for_operating_point(
            circuit,
            matrix,
            OperatingPointProbe {
                solution,
                time: 0.0,
                analysis: crate::xspice::AnalysisType::DcOp,
                junction_gmin,
            },
            linear_stamp,
        )
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_with_linear_stamp_for_operating_point<F>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        probe: OperatingPointProbe<'_>,
        linear_stamp: F,
    ) -> Option<Value>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        self.nonlinear_merit_with_startup_constraints(circuit, matrix, probe, &[], linear_stamp)
    }

    /// Globalization must judge the same equations as Newton. A hard startup
    /// voltage replaces its nodal KCL equation; rejecting its clamp current
    /// as a physical KCL error can stall an otherwise convergent IC solve.
    pub(in crate::engine::convergence) fn nonlinear_merit_with_startup_constraints<F>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        probe: OperatingPointProbe<'_>,
        constraints: &[StartupVoltageConstraint],
        mut linear_stamp: F,
    ) -> Option<Value>
    where
        F: FnMut(&mut CircuitData, &mut StaticMatrix, &mut [Value]) -> Option<BiasCurrents>,
    {
        let OperatingPointProbe {
            solution,
            time,
            analysis,
            junction_gmin,
        } = probe;
        let size = circuit.matrix_size();
        if solution.len() != size || solution.iter().any(|v| !v.is_finite()) {
            return None;
        }

        let snapshot = circuit.nonlinear_state_snapshot();
        let merit = matrix.with_probe_values(|probe, rhs| {
            let currents = linear_stamp(circuit, probe, rhs);
            let mut correction_rhs = Vec::new();
            self.try_stamp_operating_point_newton_system(
                circuit,
                probe,
                (rhs, currents),
                OperatingPointProbe {
                    solution,
                    time,
                    analysis,
                    junction_gmin,
                },
                true,
                &mut correction_rhs,
            )
            .ok()?;
            Self::apply_node_voltage_constraints_at(
                circuit,
                probe,
                rhs,
                constraints,
                solution,
                self.requires_operating_point_correction_form(circuit),
            )
            .ok()?;
            if self.requires_operating_point_correction_form(circuit) {
                return if self.config.resolved_numerical_policy().nonlinear
                    == crate::config::NonlinearPolicy::Xyce
                {
                    let norm = rhs.iter().fold(0.0_f64, |sum, value| sum.hypot(*value));
                    norm.is_finite().then_some(norm)
                } else {
                    self.direct_operating_point_residual_norm(circuit, probe, solution, rhs)
                };
            }

            // Line search compares the physical residual norm in every
            // solver, as NOX's does (Group::getNormF(), the Euclidean
            // norm); the convergence test keeps the tolerance-scaled one.
            // The scaled infinity norm asymptotes to 1/RELTOL for every large
            // disequilibrium, so better trial steps tie with the old iterate,
            // and its iterate-dependent row weights leave the Newton step no
            // descent direction for it. Either way every trial failed Armijo
            // and the search kept the old iterate: a GMIN stage never moved,
            // and an exponential source at a stiff node fell through both
            // GMIN walks to source stepping, where LTspice's GMIN stepping
            // and ngspice's dynamic GMIN solve it.
            probe
                .raw_residual_norms(solution, rhs)
                .ok()
                .map(|(_, l2_norm)| l2_norm)
                .filter(|norm| norm.is_finite())
        });
        circuit.restore_nonlinear_state(snapshot);
        merit
    }

    pub(in crate::engine::convergence) fn nonlinear_merit(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Option<Value> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.nonlinear_merit_with_linear_stamp(circuit, matrix, solution, |circuit, matrix, rhs| {
            Self::stamp_nodal_gmin(circuit, matrix, gmin_floor);
            circuit.stamp_dc_bias(matrix, rhs, 1.)
        })
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_scaled(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        source_scale: Value,
    ) -> Option<Value> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.nonlinear_merit_scaled_at_nodal_gmin(
            circuit,
            matrix,
            solution,
            source_scale,
            gmin_floor,
        )
    }

    /// [`Self::nonlinear_merit_scaled`] with a nodal GMIN stage `nodal_gmin`
    /// at or above the floor.
    pub(in crate::engine::convergence) fn nonlinear_merit_scaled_at_nodal_gmin(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        source_scale: Value,
        nodal_gmin: Value,
    ) -> Option<Value> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.nonlinear_merit_with_linear_stamp(circuit, matrix, solution, |circuit, matrix, rhs| {
            Self::stamp_nodal_gmin_stage(circuit, matrix, nodal_gmin, gmin_floor);
            circuit.stamp_dc_bias(matrix, rhs, source_scale)
        })
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_at_gmin_stage(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        stage: GminStage,
    ) -> Option<Value> {
        let floor = self.dc_nodal_gmin_floor(circuit);
        self.nonlinear_merit_with_linear_stamp_and_junction_gmin(
            circuit,
            matrix,
            solution,
            stage.junction,
            |circuit, matrix, rhs| {
                Self::stamp_nodal_gmin_stage(circuit, matrix, stage.nodal, floor);
                circuit.stamp_dc_bias(matrix, rhs, 1.)
            },
        )
    }

    pub(in crate::engine::convergence) fn nonlinear_merit_with_pseudo_transient(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        anchor_solution: &[Value],
        pseudo_conductance: Value,
    ) -> Option<Value> {
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        self.nonlinear_merit_with_linear_stamp(circuit, matrix, solution, |circuit, matrix, rhs| {
            Self::stamp_pseudo_transient_anchor(
                circuit,
                matrix,
                rhs,
                anchor_solution,
                pseudo_conductance,
            );
            Self::stamp_node_conditioning_diagonal(circuit, matrix, rhs.len(), gmin_floor);
            circuit.stamp_dc_bias(matrix, rhs, 1.)
        })
    }
}

#[cfg(test)]
mod startup_constraint_tests {
    use super::*;
    use crate::{SimulationConfig, SpiceDialect, netlist::Netlist};

    #[test]
    fn startup_merit_measures_constrained_equations_and_preserves_neighbor_kcl() {
        // A 2 V clamp on a 1k/1k divider gives exactly 1 V at its midpoint.
        // The clamp supplies 1 mA, so unconstrained KCL at held cannot vanish.
        let netlist = Netlist::parse("IC merit\nR1 held out 1k\nR2 out 0 1k\n.end\n").unwrap();
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let mut circuit = engine.build_circuit(&netlist).unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let constraints = [StartupVoltageConstraint {
                positive: 1,
                negative: 0,
                voltage: 2.0,
            }];
            let mut merit = |solution: &[Value], constraints: &[StartupVoltageConstraint]| {
                engine
                    .nonlinear_merit_with_startup_constraints(
                        &mut circuit,
                        &mut matrix,
                        OperatingPointProbe {
                            solution,
                            time: 0.0,
                            analysis: crate::xspice::AnalysisType::Transient,
                            junction_gmin: 0.0,
                        },
                        constraints,
                        |circuit, matrix, rhs| circuit.stamp_dc_bias(matrix, rhs, 1.),
                    )
                    .unwrap()
            };
            assert_eq!(merit(&[2.0, 1.0], &constraints), 0.0);
            assert!(merit(&[2.0, 1.0], &[]) > 1e-6);
            assert!(merit(&[2.0, 1.1], &constraints) > 1e-6);
            assert!(merit(&[2.1, 1.0], &constraints) > 1e-6);
        }
    }
}

#[cfg(test)]
mod fixed_point_tests {
    use super::*;
    use crate::netlist::Netlist;

    #[test]
    fn a_candidate_whose_next_correction_passes_the_node_test_is_a_fixed_point() {
        // Teraohm resistors keep the KCL residual of either offset below the
        // 1 pA current tolerance, so the next correction alone decides.
        let netlist = Netlist::parse(
            r#"
v1 a 0 dc 5
r1 a b 1e12
r2 b 0 1e12
.op
.end
"#,
        )
        .expect("divider parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("divider builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("divider solves");
        let tap = circuit
            .node_names_sorted()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("b"))
            .expect("tap node exists");
        let node_tolerance =
            engine.voltage_reltol() * solution[tap].abs() + engine.voltage_abstol();

        // 40 uV off the tap: beyond vntol, inside niconv.c's reltol * |v| +
        // vntol, with a KCL residual near 1e-16 A.
        let mut near = solution.clone();
        near[tap] += 4.0e-5;
        assert!(4.0e-5 > engine.voltage_abstol() && 4.0e-5 < node_tolerance);
        assert!(
            engine
                .try_nonlinear_residual_converged(&mut circuit, &mut matrix, &near)
                .expect("probe stamps"),
            "a correction inside the node tolerance must close the solve"
        );
        // 4 mV off: beyond the node test, with a KCL residual near 1e-14 A.
        let mut far = solution;
        far[tap] += 4.0e-3;
        assert!(4.0e-3 > node_tolerance);
        assert!(
            !engine
                .try_nonlinear_residual_converged(&mut circuit, &mut matrix, &far)
                .expect("probe stamps"),
            "a correction beyond the node tolerance must not"
        );
    }
}

#[cfg(all(test, feature = "veriloga-model-diode-cmc"))]
mod tests {
    use super::*;
    use crate::netlist::Netlist;

    fn generated_diode_current(circuit: &CircuitData) -> Value {
        circuit
            .device_op_report()
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("d1"))
            .and_then(|entry| {
                entry
                    .params
                    .iter()
                    .find_map(|(name, value)| (*name == "id").then_some(*value))
            })
            .expect("generated diode reports its anode current")
    }

    #[test]
    fn accepted_dc_polish_refreshes_generated_terminal_current_at_returned_solution() {
        let netlist = Netlist::parse(
            r#"
v1 a 0 dc 0.6
d1 a 0 dcmc
.model dcmc d level=2002
.op
.end
"#,
        )
        .expect("generated nonlinear diode fixture parses");
        let mut engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("generated nonlinear diode circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("generated nonlinear diode operating point converges");

        // Give the static proof a deliberately nearby candidate. The voltage
        // source returns the node to its accepted value, while the nonlinear
        // generated current differs at the candidate and polished points.
        engine.config.convergence_config.voltage_abstol = 1.0e-5;
        let anode = circuit
            .node_names_sorted()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("a"))
            .expect("anode node exists");
        let mut candidate = solution.clone();
        candidate[anode] += 1.0e-7;
        matrix.with_probe_values(|probe, rhs| {
            engine
                .try_stamp_static_probe_nonlinear_devices_for_dc(
                    &mut circuit,
                    probe,
                    rhs,
                    &candidate,
                )
                .expect("candidate observation succeeds");
        });
        let candidate_current = generated_diode_current(&circuit);

        let polished = engine
            .dc_static_probe_polished_solution(&mut circuit, &mut matrix, &candidate)
            .expect("nearby nonlinear candidate is polished");
        engine
            .try_observe_dc_operating_point(&mut circuit, &mut matrix, &polished)
            .expect("accepted polished point is observed");
        let polished_current = generated_diode_current(&circuit);

        assert!(
            (polished[anode] - candidate[anode]).abs() > 0.0,
            "polish must move the nonlinear candidate"
        );
        assert!(
            (polished_current - candidate_current).abs() > f64::EPSILON,
            "accepted OP current must be observed at the returned solution, not retained from the proof candidate"
        );
    }

    #[test]
    fn rejected_dc_polish_fallback_refreshes_generated_terminal_current() {
        let netlist = Netlist::parse(
            r#"
v1 a 0 dc 0.6
d1 a 0 dcmc
.model dcmc d level=2002
.op
.end
"#,
        )
        .expect("generated nonlinear diode fixture parses");
        let mut engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("generated nonlinear diode circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("generated nonlinear diode operating point converges");

        let anode = circuit
            .node_names_sorted()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("a"))
            .expect("anode node exists");
        let current_at_solution = generated_diode_current(&circuit);
        let mut fallback = solution;
        fallback[anode] += 1.0e-7;

        // An exact-zero polish tolerance rejects the nearby vector, so the
        // caller will retain it as the fallback result.
        engine.config.convergence_config.voltage_abstol = 1.0e-15;
        assert!(
            engine
                .dc_static_probe_polished_solution(&mut circuit, &mut matrix, &fallback)
                .is_none(),
            "nearby fallback must be rejected by exact fixed-point polish"
        );
        engine
            .try_observe_dc_operating_point(&mut circuit, &mut matrix, &fallback)
            .expect("fallback point is observed");
        let fallback_current = generated_diode_current(&circuit);

        assert!(
            (fallback_current - current_at_solution).abs() > f64::EPSILON,
            "fallback OP current must be refreshed at the returned vector"
        );
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod indirect_tolerance_tests {
    use super::*;

    #[test]
    fn indirect_current_equations_do_not_pass_voltage_residual_tolerance() {
        let report = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(
                "module regulator(p); inout p; electrical p; parameter integer enabled=1;
            analog if(enabled) V(p): I(p)==2e-10; endmodule",
                None,
            )
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1],
        )
        .unwrap();
        device.set_branch_current_indices(&[2]);
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("p");
        circuit.allocate_branch_named("X");
        circuit.add_veriloga_device(device);
        let mut engine = Engine::default();
        engine.config.convergence_config.current_abstol = 1e-9;
        engine.config.convergence_config.voltage_abstol = 1e-6;
        let mut matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();
        let residual = [0.0, 2e-10];
        // The 0.2 nA error must fail the authored 1 pA current equation,
        // although it is below both global default absolute tolerances.
        assert!(
            engine
                .residual_inf_norm(&circuit, &mut matrix, &[0.0; 2], &residual)
                .unwrap()
                > 1.0
        );
        assert!(
            engine
                .direct_operating_point_residual_norm(&circuit, &matrix, &[0.0; 2], &residual)
                .unwrap()
                > 1.0
        );
        let device = circuit.veriloga_devices.iter_mut().next().unwrap();
        assert!(device.set_parameter("enabled", 0.0));
        device.try_resolve_parameter_defaults().unwrap();
        // The disabled source pins a current with the simulator current tolerance.
        assert!(
            engine
                .residual_inf_norm(&circuit, &mut matrix, &[0.0; 2], &residual)
                .unwrap()
                < 1.0
        );
        assert!(
            engine
                .direct_operating_point_residual_norm(&circuit, &matrix, &[0.0; 2], &residual)
                .unwrap()
                < 1.0
        );
    }
}

#[cfg(test)]
mod physical_bias_tests {
    use super::*;

    #[test]
    fn residual_rounding_borrows_electrical_unknowns_and_masks_only_private_states() {
        let mut circuit = CircuitData::new();
        let solution = [2., 3., 4.];
        let point = Engine::operating_point_rounding_point(&circuit, &solution);
        assert!(std::ptr::eq(point.as_ptr(), solution.as_ptr()));
        circuit.non_electrical_state_nodes.extend([0, 2, 4]);
        let point = Engine::operating_point_rounding_point(&circuit, &solution);
        assert_eq!(point.as_ref(), [2., 0., 4.]);
        assert_eq!(solution, [2., 3., 4.]);
    }

    #[test]
    fn physical_probe_rejects_perturbed_currents_and_constraints_and_preserves_live_stamps() {
        let deck =
            crate::Netlist::parse("test\nV1 a 0 1\nR1 a 0 1k\n.options rshunt=1k\n.op\n.end\n")
                .unwrap();
        let engine = Engine::default().resolved_for_netlist(&deck);
        let mut circuit = engine.build_circuit(&deck).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&deck, &mut circuit, &mut matrix)
            .unwrap();
        assert!((solution[1] + 0.002).abs() < 1e-12);
        let before = matrix.stored_entries().collect::<Vec<_>>();
        // Exercise the post-correction gate even though this small deck
        // needed no stabilization of its own.
        circuit.dc_nodal_floor_retained = true;
        for (candidate, expected) in [
            ([1., 0.], "KCL at node A"),
            ([0., 0.], "constraint at branch V1"),
        ] {
            let error = engine
                .ensure_solved_dc_paths_to_ground(&mut circuit, &mut matrix, &candidate)
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        engine
            .ensure_solved_dc_paths_to_ground(&mut circuit, &mut matrix, &solution)
            .unwrap();
        assert_eq!(before, matrix.stored_entries().collect::<Vec<_>>());
    }
}
