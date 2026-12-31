//! Linear, nonlinear, and transient operating-point solve entry points.

use super::continuation::SourceContinuationPolicy;
use super::*;
#[cfg(test)]
use crate::SpiceDialect;
use crate::config::NonlinearPolicy;
use crate::engine::core::{StartupVoltageConstraint, StartupVoltageHints};

/// How many deficient rows the prose names before it summarizes the rest.
pub(in crate::engine::convergence) const SINGULAR_ROWS_SHOWN: usize = 8;

/// The largest system whose Newton solve is repeated in other factors until
/// it meets the strict backward-error certificate. That repeat costs a large
/// system many times the solve itself.
const CERTIFIED_NEWTON_UNKNOWNS: usize = 128;

/// Whether a DC linear solve keeps the strict backward-error certificate.
///
/// A Newton iteration's convergence and residual tests judge its iterate, so
/// its solve returns a finite candidate that misses only the certificate.
/// Systems of at most [`CERTIFIED_NEWTON_UNKNOWNS`] unknowns keep the
/// certificate and the extended-precision retry behind it, as do probe,
/// polish and tangent solves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::engine::convergence) enum DcSolve {
    NewtonIteration,
    Certified,
}

/// Report a device that could not evaluate finitely in preference to an
/// iteration count.
///
/// Once the direct Newton has rejected an iterate for a non-finite device
/// evaluation, every convergence aid is deforming the same unevaluable
/// equations; each reports its own exhausted budget. That number tells the
/// user nothing the original diagnostic does not tell them better.
///
/// An exhausted budget is the only thing this replaces. An aid also returns
/// outcomes that are not about the iterate at all: a cancellation or an
/// expired time budget, which say the caller stopped the run, and structural
/// `Circuit`/`Solver` failures, which describe a different fault than the one
/// the direct Newton could not evaluate. Replacing a stop loses the outcome --
/// `is_stopped()` answers false, so the materializer files a cancelled run as
/// a broken deck and a cancelled sweep takes its next point -- and replacing a
/// structural failure hides it behind a stale diagnostic.
fn prefer_nonfinite_trial_failure(
    fallback: SimulationError,
    nonfinite_direct_failure: &Option<crate::device::NonFiniteTrialError>,
) -> SimulationError {
    match (&fallback, nonfinite_direct_failure) {
        // Keep the classification, not just the sentence: a caller above this
        // one — the transient gmin rescue, for instance — decides whether to
        // retry from the variant, and a rescue that turned a rejectable trial
        // into an ordinary circuit error would end the run the dt cut was
        // about to save.
        (
            SimulationError::ConvergenceFailed(_) | SimulationError::ContinuationFailed(_),
            Some(trial),
        ) => SimulationError::NonFiniteTrial(Box::new(trial.clone())),
        _ => fallback,
    }
}

/// Name the matrix rows behind a singular linear system so the user sees
/// which node or branch carries no constraining equation instead of a bare
/// "matrix is singular".
///
/// Name the deficient rows once, for both the sentence and the attribution.
///
/// Two readers of one fact: the prose a person reads and the site list a
/// canvas marks. Deriving both here keeps them from drifting into naming
/// different rows for the same singular system.
fn singular_system_failure(
    circuit: &CircuitData,
    matrix: &StaticMatrix,
) -> (String, Option<ConvergenceDiagnostic>) {
    let rows = matrix.deficient_rows();
    #[cfg(feature = "veriloga")]
    let feedback_hint = if circuit
        .veriloga_instance_modules
        .values()
        .any(|module| module.hir.internal_nodes.iter().any(|node| node.is_state))
    {
        ". Check that feedback fixes the DC state of each implicit integrator and Laplace pole at zero"
    } else {
        ""
    };
    #[cfg(not(feature = "veriloga"))]
    let feedback_hint = "";
    if rows.is_empty() {
        if let Some(message) = overwhelming_conductance(circuit, matrix) {
            return (message, None);
        }
        return (
            format!(
                "matrix is singular with no structurally empty rows; the usual causes are \
             loops of ideal voltage sources/inductors or duplicate constraints on one \
             node pair (run `rspice check` for a topology report){feedback_hint}"
            ),
            None,
        );
    }
    let node_names = circuit.node_names_sorted();
    let branch_names = circuit.branch_names_sorted();
    let num_nodes = circuit.num_nodes();
    let named = rows.len().min(ConvergenceDiagnostic::MAX_NAMED_SITES);
    let sites: Vec<ConvergenceSite> = rows[..named]
        .iter()
        .map(|&row| {
            if row < num_nodes {
                ConvergenceSite {
                    name: match node_names.get(row) {
                        Some(name) => name.clone(),
                        None => format!("#{}", row + 1),
                    },
                    kind: ConvergenceSiteKind::Node,
                    residual: None,
                }
            } else {
                ConvergenceSite {
                    name: match branch_names.get(row - num_nodes) {
                        Some(name) => name.clone(),
                        None => format!("#{}", row - num_nodes + 1),
                    },
                    kind: ConvergenceSiteKind::Branch,
                    residual: None,
                }
            }
        })
        .collect();
    let mut shown: Vec<String> = sites
        .iter()
        .take(SINGULAR_ROWS_SHOWN)
        .map(|site| {
            let noun = match site.kind {
                ConvergenceSiteKind::Node => "node",
                ConvergenceSiteKind::Branch => "branch",
            };
            // An unnamed row is shown by position, unquoted, exactly as it
            // was before this list gained a second reader.
            if site.name.starts_with('#') {
                format!("{noun} {}", site.name)
            } else {
                format!("{noun} '{}'", site.name)
            }
        })
        .collect();
    if rows.len() > SINGULAR_ROWS_SHOWN {
        shown.push(format!("... {} more", rows.len() - SINGULAR_ROWS_SHOWN));
    }
    let message = format!(
        "matrix is singular: no equation constrains {} — the node(s) are floating or the \
         element wiring is inconsistent{feedback_hint}",
        shown.join(", ")
    );
    let diagnostic = ConvergenceDiagnostic {
        class: ConvergenceFailureClass::SingularSystem,
        sites,
        elided_sites: rows.len() - named,
        failure_message: message.clone(),
    };
    (message, Some(diagnostic))
}

/// The conductance that cuts a group of nodes off from the rest of `matrix`
/// by its rounding, in words; `None` when none does.
///
/// A node equation sums the conductances that meet at the node, so an element
/// below the last digit of the largest is gone from the sum. Nodes joined by
/// such large conductances, whose every other element is that small, have
/// nothing left that sets their voltage, and the system is singular although
/// the circuit is not.
fn overwhelming_conductance(circuit: &CircuitData, matrix: &StaticMatrix) -> Option<String> {
    let num_nodes = circuit.num_nodes();
    let mut scale = vec![0.0; num_nodes];
    let mut links = Vec::new();
    let mut balance = vec![0.0; num_nodes];
    let mut terms = vec![0.0; num_nodes];
    let mut anchored = vec![false; num_nodes];
    for (row, column, value) in matrix.stored_entries() {
        if row >= num_nodes || value == 0.0 {
            continue;
        }
        if column >= num_nodes {
            // A branch current: a source or an inductor holds the node.
            anchored[row] = true;
            continue;
        }
        let magnitude = value.abs();
        scale[row] = magnitude.max(scale[row]);
        terms[row] += 1.0;
        if row == column {
            balance[row] += magnitude;
        } else {
            balance[row] -= magnitude;
            links.push((row, column, magnitude));
        }
    }
    let hidden = |row: usize, magnitude: Value| magnitude <= Value::EPSILON * scale[row];
    let mut group: Vec<usize> = (0..num_nodes).collect();
    fn root(group: &mut [usize], mut node: usize) -> usize {
        while group[node] != node {
            group[node] = group[group[node]];
            node = group[node];
        }
        node
    }
    for &(row, column, magnitude) in &links {
        if !hidden(row, magnitude) && !hidden(column, magnitude) {
            let (row, column) = (root(&mut group, row), root(&mut group, column));
            group[row] = column;
        }
    }
    let mut holds = vec![false; num_nodes];
    for row in 0..num_nodes {
        // What the diagonal holds beyond the links goes to ground.
        let grounded = balance[row] > terms[row] * Value::EPSILON * scale[row];
        holds[root(&mut group, row)] |= anchored[row] || grounded;
    }
    let mut hides = vec![false; num_nodes];
    for &(row, _, magnitude) in &links {
        hides[root(&mut group, row)] |= hidden(row, magnitude);
    }
    let &(row, column, conductance) = links
        .iter()
        .filter(|link| {
            let group = root(&mut group, link.0);
            hides[group] && !holds[group]
        })
        .max_by(|a, b| a.2.total_cmp(&b.2))?;
    let names = circuit.node_names_sorted();
    let name = |row: usize| names.get(row).map_or("?", String::as_str);
    Some(format!(
        "the conductance between nodes '{}' and '{}' is {conductance:.3e} S, so large that the \
         other elements at these nodes are lost in its rounding; check the temperature and the \
         model parameters of the device between them",
        name(row),
        name(column)
    ))
}

impl Engine {
    pub(in crate::engine::convergence) fn dc_solve_denominator_floors(
        circuit: &CircuitData,
        size: usize,
    ) -> Option<Vec<Value>> {
        (!circuit.behavioral_sources.is_empty()).then(|| vec![1.0; size])
    }

    pub(in crate::engine) fn requires_vbic_correction_form(circuit: &CircuitData) -> bool {
        // A milliohm branch can connect nearly equal voltages while carrying
        // nanoamperes. Preserve those small currents by solving for increments.
        // Thermal derivatives near an Early-voltage cutoff can also make
        // absolute companions too large to retain physical branch currents.
        circuit.bjts.devices.iter().any(|bjt| bjt.mna_promoted())
    }

    /// Whether Newton corrections take generated Verilog-A rows from the
    /// devices' physical residuals
    /// ([`CircuitData::stamp_generated_veriloga_physical`]) rather than their
    /// companions. The Xyce policy sums F from the device loads
    /// in every analysis. A companion `J*x - I` across a module's milliohm
    /// branch, and the matrix slots that sum its kilosiemens, round the
    /// branch's picoamperes to `J*|x|*eps`, and the companion system's
    /// solution keeps that rounding. A node the circuit holds on picosiemens
    /// then settles visibly off its operating point, and the OneStep
    /// trapezoid, which adds half the previous step's F-B to the next
    /// residual (N_TIA_OneStep.C:247-251), injects the rounding with
    /// alternating sign into every later step.
    ///
    /// [`CircuitData::stamp_generated_veriloga_physical`]: crate::circuit::CircuitData::stamp_generated_veriloga_physical
    pub(in crate::engine) fn generated_rows_are_physical(&self, circuit: &CircuitData) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.config.resolved_numerical_policy().nonlinear == NonlinearPolicy::Xyce
                && circuit.has_generated_veriloga_devices()
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        {
            let _ = circuit;
            false
        }
    }

    /// Whether the operating-point Newton solves for corrections against
    /// directly assembled physical currents. A behavioral expression can
    /// have a small value and a large slope: for example, at V(in) = 1,
    /// `1e9*(V(in)-1)+1n` carries 1 nA that forming `J*x-I` erases.
    /// Choose the coordinates from the topology, so the iteration, its
    /// startup constraints and its residual probe always agree.
    pub(in crate::engine) fn requires_operating_point_correction_form(
        &self,
        circuit: &CircuitData,
    ) -> bool {
        Self::requires_vbic_correction_form(circuit)
            || self.generated_rows_are_physical(circuit)
            || circuit.behavioral_sources.has_solution_dependent_sources()
    }

    pub(in crate::engine::convergence) fn solve_direct_dc_correction(
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        denominator_floors: Option<&[Value]>,
        anchor: &[Value],
        solution: &mut Vec<Value>,
        role: DcSolve,
    ) -> Result<(), SimulationError> {
        Self::solve_dc_linearization_system(matrix, rhs, denominator_floors, solution, role)?;
        for (value, previous) in solution.iter_mut().zip(anchor) {
            *value += previous;
        }
        Ok(())
    }

    /// Solve the linear system of one DC or transient Newton iteration; see
    /// [`DcSolve`]. A transient step whose solve is refused is cut and
    /// retried, so its small systems keep the certificate as the DC ones do.
    pub(in crate::engine) fn solve_dc_newton_iteration(
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        if rhs.len() > CERTIFIED_NEWTON_UNKNOWNS {
            matrix.solve_newton_into(rhs, solution)
        } else {
            matrix.solve_into(rhs, solution)
        }
    }

    /// The most unknowns whose [`Self::solve_transient_newton_iteration`]
    /// answers only with a certified solution.
    pub(in crate::engine) const fn largest_certified_transient_solve() -> usize {
        CERTIFIED_NEWTON_UNKNOWNS
    }

    /// Solve the linear system of one Newton iteration of a transient step.
    ///
    /// An answer that misses its certificate is refused at any size until the
    /// matrix extends such solves: the caller then assembles the exact sums
    /// that settle it.
    ///
    /// A wave of an N-port that carries nothing, such as the reflection of a
    /// matched line or the odd mode of a pair driven alike, holds roundings of
    /// the waves beside it. The certificate reads them as values of its own
    /// and can refuse every solve of a run, which no shorter step mends. A
    /// circuit `with_nports` leaves such a solve to the iteration's own tests,
    /// the residual's among them, as one of many unknowns does.
    pub(in crate::engine) fn solve_transient_newton_iteration(
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        with_nports: bool,
    ) -> Result<(), SolverError> {
        if with_nports {
            return matrix.solve_newton_into(rhs, solution);
        }
        let before = matrix.newton_certificate_misses();
        Self::solve_dc_newton_iteration(matrix, rhs, solution)?;
        let after = matrix.newton_certificate_misses();
        if after.count > before.count && !matrix.extends_unsettled_solves() {
            return Err(SolverError::InaccurateSolution(after.worst_componentwise));
        }
        Ok(())
    }

    /// Solve the linear system of one Newton iteration of a step of shooting,
    /// whose grid is fixed.
    ///
    /// No shorter step is left to try, so a solve that misses the certificate
    /// goes to the iteration's own tests, the residual's among them, in every
    /// circuit. A circuit `with_nports` goes there at once: it can miss the
    /// certificate at every solve of a run, and each would be done twice.
    pub(in crate::engine) fn solve_shooting_newton_iteration(
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        with_nports: bool,
    ) -> Result<(), SolverError> {
        if with_nports {
            return matrix.solve_newton_into(rhs, solution);
        }
        match matrix.solve_into(rhs, solution) {
            Err(SolverError::InaccurateSolution(_)) => matrix.solve_newton_into(rhs, solution),
            solved => solved,
        }
    }

    pub(in crate::engine::convergence) fn solve_dc_linearization_system(
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        denominator_floors: Option<&[Value]>,
        solution: &mut Vec<Value>,
        role: DcSolve,
    ) -> Result<(), SimulationError> {
        let solved = match role {
            DcSolve::NewtonIteration => Self::solve_dc_newton_iteration(matrix, rhs, solution),
            DcSolve::Certified => matrix.solve_into(rhs, solution),
        };
        match solved {
            Ok(()) => Ok(()),
            Err(crate::solver::SolverError::InaccurateSolution(original_error)) => {
                log::debug!(
                    "sparse DC solve failed strict backward-error certification; retrying with extended precision"
                );
                if let Ok(extended_solution) = matrix.solve_extended(rhs) {
                    *solution = extended_solution;
                    return Ok(());
                }
                let Some(denominator_floors) = denominator_floors else {
                    return Err(SimulationError::Solver(
                        crate::solver::SolverError::InaccurateSolution(original_error),
                    ));
                };
                log::debug!(
                    "strict algebraic backward-error check rejected a behavioral DC Jacobian; retrying with physical row scales before the circuit residual audit"
                );
                matrix
                    .solve_into_with_row_denominator_floors(rhs, denominator_floors, solution)
                    .map_err(SimulationError::Solver)
            }
            Err(error) => Err(SimulationError::Solver(error)),
        }
    }

    /// The failure of a linear aid whose last stage, the circuit's own
    /// system, did not solve.
    ///
    /// An aid that solved no stage at all made no progress to report: the
    /// circuit's own system failed as it did for the direct solve, and is
    /// reported the same way. One that solved a deformed stage reports the
    /// stage, since that solution is exactly what it refuses to return. A
    /// singular system names the rows no equation constrains either way, and
    /// the attribution keys on that sentence, which the failure quotes.
    pub(in crate::engine::convergence) fn linear_continuation_failure(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        mut failure: crate::analysis::error::ContinuationFailure,
        error: SolverError,
    ) -> SimulationError {
        if failure.reached.is_none() {
            return if matches!(error, SolverError::SingularMatrix) {
                self.singular_system_error(circuit, matrix)
            } else {
                SimulationError::Solver(error)
            };
        }
        failure.cause = Some(if matches!(error, SolverError::SingularMatrix) {
            let (message, diagnostic) = singular_system_failure(circuit, matrix);
            if let Some(diagnostic) = diagnostic {
                self.record_convergence(|quality| quality.record_failure_diagnostic(diagnostic));
            }
            message
        } else {
            error.to_string()
        });
        failure.into()
    }

    /// Refuse a singular system, recording which rows carry no equation.
    fn singular_system_error(
        &self,
        circuit: &CircuitData,
        matrix: &StaticMatrix,
    ) -> SimulationError {
        let (message, diagnostic) = singular_system_failure(circuit, matrix);
        if let Some(diagnostic) = diagnostic {
            self.record_convergence(|quality| quality.record_failure_diagnostic(diagnostic));
        }
        SimulationError::Circuit(message)
    }

    /// Where opposing sources expose a small series voltage, solve
    /// relative to the known rail potentials. Merely projecting them
    /// afterwards would leave load voltages and branch currents stale.
    fn solve_linear_bias(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &[Value],
        roundoff: crate::circuit::StampRemainders,
    ) -> Result<Vec<Value>, SolverError> {
        let Some(stack) =
            circuit
                .voltage_sources
                .bias_offsets(circuit.num_nodes(), rhs, !roundoff.is_empty())
        else {
            return matrix.solve(rhs);
        };
        let mut offset = vec![0.0; rhs.len()];
        for &(node, _, voltage) in &stack {
            offset[node] = voltage;
        }
        let mut shifted = matrix.correction_rhs(rhs, &offset)?;
        roundoff.finish(&mut shifted);
        // The stack satisfies its constraints by construction. Subtracting
        // adjacent rounded potentials could lose their small difference.
        for &(_, row, _) in &stack {
            shifted[row] = 0.0;
        }
        let mut solution = matrix.solve(&shifted)?;
        for (node, _, voltage) in stack {
            solution[node] = voltage;
        }
        let rows = (0..rhs.len()).collect::<Vec<_>>();
        let ratio = matrix.componentwise_backward_error_by_rows(&solution, rhs, &rows)?;
        if ratio > 1.0 {
            return Err(SolverError::InaccurateSolution(ratio));
        }
        Ok(solution)
    }

    /// Solve a linear circuit (no nonlinear devices)
    pub(crate) fn solve_linear_with_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let size = circuit.matrix_size();
        let mut rhs = vec![0.0; size];
        let assemble = |circuit: &mut CircuitData,
                        matrix: &mut StaticMatrix,
                        rhs: &mut Vec<Value>,
                        gmin_floor: Value|
         -> Result<crate::circuit::StampRemainders, SimulationError> {
            matrix.clear_values();
            rhs.fill(0.0);
            if circuit.has_linear_dc_current_mix() {
                Self::stamp_nodal_gmin(circuit, matrix, gmin_floor);
                circuit.stamp_linear_dc_current_mix(matrix, rhs, &vec![0.; size])?;
                return Ok(Default::default());
            }
            if !circuit.vccs.is_empty()
                && circuit.current_sources.len() > 1
                && circuit.behavioral_sources.is_empty()
            {
                Self::stamp_nodal_gmin(circuit, matrix, gmin_floor);
                let mut currents = circuit.stamp_dc_bias(matrix, rhs, 1.);
                return Ok(BiasCurrents::take_roundoff(&mut currents));
            }
            self.stamp_dc_direct(circuit, matrix, rhs, gmin_floor);
            if !circuit.behavioral_sources.is_empty()
                && !circuit.behavioral_sources.has_solution_dependent_sources()
            {
                let zero_solution = vec![0.0; size];
                circuit
                    .stamp_behavioral_sources(matrix, rhs, &zero_solution, 0.0)
                    .map_err(SimulationError::from)?;
            }
            Ok(Default::default())
        };
        let last_err = loop {
            let try_zero = self.tries_zero_dc_nodal_floor(circuit);
            let roundoff = if try_zero {
                // Mark this assembly just like the nonlinear bias attempt.
                // Extra rounding protection for open resistive islands
                // belongs to the bias only, never the transient companion.
                circuit.zero_dc_nodal_floor = true;
                let assembled = assemble(circuit, matrix, &mut rhs, 0.0);
                circuit.zero_dc_nodal_floor = false;
                assembled?
            } else {
                let floor = self.dc_nodal_gmin_floor(circuit);
                assemble(circuit, matrix, &mut rhs, floor)?
            };
            let result = Self::solve_linear_bias(circuit, matrix, &rhs, roundoff);
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // A physical return can be far weaker than the numerical
            // shunt. Retry a failed certificate with the exact stamp sums
            // before adding that shunt, just as in the nonlinear solve.
            if matches!(result, Err(SolverError::InaccurateSolution(_)))
                && !matrix.extends_unsettled_solves()
            {
                matrix.extend_unsettled_solves();
                continue;
            }
            let error = match result {
                Ok(solution) => return Ok(solution),
                Err(error) if !try_zero => break error,
                Err(error) => SimulationError::Solver(error),
            };
            if !self.hold_nodes_without_dc_path(circuit, matrix, &error) {
                self.retain_dc_nodal_floor(circuit, matrix, &error);
            }
        };
        if matches!(last_err, SolverError::SingularMatrix) && rhs.iter().all(|&value| value == 0.0)
        {
            // Floating LU may round a small Schur pivot to zero in a regular
            // homogeneous system. Zero is its unique solution only when the
            // original assembled coefficients have full rank. A zero residual
            // alone would also accept a genuinely singular circuit.
            let mut limits = self.config.resource_limits;
            limits.max_result_values = limits.max_result_values.saturating_sub(rhs.len());
            if crate::numerics::exact_constraints::has_full_rank(
                size,
                matrix.stored_entries(),
                limits,
                abort,
            )? {
                return Ok(rhs);
            }
        }
        let conv_cfg = &self.config.convergence_config;

        // An aid answers only with the circuit's own solution. When none
        // can, a failure naming a deformed stage an aid did solve says more
        // than the circuit's own system failing at every stage alike.
        let mut aid_failure: Option<SimulationError> = None;
        let mut keep_failure = |error: SimulationError| {
            if !matches!(aid_failure, Some(SimulationError::ContinuationFailed(_))) {
                aid_failure = Some(error);
            }
        };
        if conv_cfg.gmin_stepping {
            self.record_convergence(|quality| {
                if quality.gmin_stepping_count == 0 {
                    log::warn!("direct DC solve failed; falling back to gmin stepping.");
                }
                quality.record_gmin_stepping();
            });
            match self.gmin_stepping(circuit, matrix) {
                Ok(sol) => return Ok(sol),
                Err(error) => keep_failure(error),
            }
        }

        if conv_cfg.source_stepping {
            self.record_convergence(|quality| {
                if quality.source_stepping_count == 0 {
                    log::warn!("gmin stepping did not converge; falling back to source stepping.");
                }
                quality.record_source_stepping();
            });
            match self.source_stepping(circuit, matrix) {
                Ok(sol) => return Ok(sol),
                Err(error) => keep_failure(error),
            }
        }
        if let Some(error) = aid_failure {
            return Err(error);
        }

        if matches!(last_err, crate::solver::SolverError::SingularMatrix) {
            return Err(self.singular_system_error(circuit, matrix));
        }
        Err(SimulationError::Solver(last_err))
    }

    /// Solve nonlinear DC with optional node-voltage hint overrides.
    ///
    /// Performs a linear pre-solve to get a warm-start initial guess, which
    /// helps convergence especially for BJT circuits where starting from 0V
    /// puts the transistor in an unphysical state. `node_hints` entries are
    /// independent difference equations with node IDs using the standard
    /// 1-based non-ground circuit numbering (zero is ground).
    pub(crate) fn solve_nonlinear_with_node_hints_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        hints: &StartupVoltageHints,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let node_hints = &hints.constraints;
        let size = circuit.matrix_size();
        let xyce_zero_start =
            self.config.resolved_numerical_policy().nonlinear == NonlinearPolicy::Xyce;
        let entry_state = xyce_zero_start.then(|| circuit.nonlinear_state_snapshot());
        // Xyce's DCOP Newton solve starts from the zero global solution,
        // takes its full limited step (`NoGainProjection::Unprojected`) and
        // lets each device apply its init-junction policy locally. In
        // particular, its GP BJT writes tVCrit only into the device's VBE
        // state; a resistor-only presolve followed by a generic 0.7 V BJT
        // correction takes a different NOX path and can produce a different
        // legitimately accepted approximate operating point. Native and
        // ngspice modes retain RSpice's robust linear warm start.
        let unhinted = !hints.has_nodesets && node_hints.is_empty();
        let mut initial_guess = if xyce_zero_start {
            vec![0.0; size]
        } else if let Some(rails) = unhinted
            .then(|| {
                Self::bsim4_rail_guess(circuit, |source| circuit.voltage_sources.dc_values[source])
            })
            .flatten()
            .filter(|rails| rails.driven)
        {
            rails.voltages
        } else {
            self.robust_operating_point_initial_guess(circuit, matrix, size)
        };
        Self::seed_node_voltage_hints(circuit, &mut initial_guess, node_hints);

        let primary = self.solve_nonlinear_from_seed_with_node_hints(
            circuit,
            matrix,
            initial_guess,
            hints,
            if xyce_zero_start {
                NoGainProjection::Unprojected
            } else {
                NoGainProjection::Projected
            },
            abort,
        );
        match primary {
            Ok(solution) => Ok(solution),
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(primary_error)
                if xyce_zero_start && Self::is_recoverable_startup_error(&primary_error) =>
            {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if let Some(entry_state) = entry_state {
                    circuit.restore_nonlinear_state(entry_state);
                }
                let mut recovery = self.robust_operating_point_initial_guess(circuit, matrix, size);
                Self::seed_node_voltage_hints(circuit, &mut recovery, node_hints);
                log::debug!(
                    "Xyce-compatible zero-start DC solve failed ({primary_error}); retrying from the robust linear operating-point seed."
                );
                self.solve_nonlinear_from_seed_with_node_hints(
                    circuit,
                    matrix,
                    recovery,
                    hints,
                    NoGainProjection::Projected,
                    abort,
                )
            }
            Err(error) => Err(error),
        }
    }

    pub(in crate::engine) fn is_recoverable_startup_error(error: &SimulationError) -> bool {
        match error {
            SimulationError::ConvergenceFailed(_) | SimulationError::ContinuationFailed(_) => true,
            SimulationError::Solver(crate::solver::SolverError::InvalidCircuit(_)) => false,
            SimulationError::Solver(_) => true,
            // `NonFiniteTrial` is deliberately NOT recoverable here. It is how
            // a model reports its own evaluation refusal, and the startup
            // ladders this predicate guards must let that survive — including
            // during a nodeset interval, which is what
            // `nodeset_model_evaluation_errors_are_not_discarded_as_startup_nonconvergence`
            // pins. The one place the classification was wrong is the linear
            // seed assembly, where the "iterate" is a fixed all-zero probe
            // rather than a point the solver proposed; that site reports the
            // unsolvable system it produces instead (`Self::linear_seed_probe_error`).
            // The outermost transient startup (`solve_transient_initial_solution`)
            // alone goes further: it hands a non-finite trial to the DC aids
            // and reports it only when every aid fails.
            _ => false,
        }
    }

    fn robust_operating_point_initial_guess(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        size: usize,
    ) -> Vec<Value> {
        let linear_presolve = self.linear_presolve_for_guess(circuit, matrix);
        let seed_neutral_bjt_junctions = linear_presolve.is_none();
        let mut guess = linear_presolve.unwrap_or_else(|| vec![0.0; size]);
        Self::apply_bjt_initial_guess_correction(&mut guess, circuit, seed_neutral_bjt_junctions);
        Self::apply_b3soi_pd_initial_guess_correction(&mut guess, circuit);
        Self::apply_bsim4_internal_gate_initial_guess_correction(&mut guess, circuit);
        Self::apply_vbic_internal_initial_guess_correction(&mut guess, circuit);
        guess
    }

    fn solve_nonlinear_from_seed_with_node_hints(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        mut initial_guess: Vec<Value>,
        hints: &StartupVoltageHints,
        projection: NoGainProjection,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let node_hints = &hints.constraints;
        if hints.has_nodesets || !node_hints.is_empty() {
            match Self::with_nodeset_phase(circuit, hints.has_nodesets, |circuit| {
                self.solve_nodeset_held_startup(
                    circuit,
                    matrix,
                    &initial_guess,
                    node_hints,
                    HeldStartup::Dc,
                    abort,
                )
            }) {
                Ok(nodeset_solution) => {
                    initial_guess = nodeset_solution;
                }
                Err(err) if Self::is_recoverable_startup_error(&err) => {
                    if node_hints.is_empty() {
                        log::debug!(
                            "NODESET-constrained DC startup did not converge: {err}; continuing from hinted seed."
                        );
                    } else {
                        Self::warn_nodesets_not_held(circuit, node_hints, &err);
                    }
                }
                Err(err) => return Err(err),
            }
        }

        self.solve_operating_point_newton(circuit, matrix, Some(&initial_guess), projection, abort)
    }

    /// An operating point that holds each `.IC` node at its value. The
    /// nodeset phase runs first when an authored `.NODESET` or a model asks
    /// for it, with the `.IC` nodes held through it; the operating point then
    /// solves from there with the `.IC` nodes alone held. Both solves start
    /// where the forced `.IC` operating point does, from zero.
    ///
    /// With a `tie_conductance` the operating point holds each `.IC` node
    /// against ground through that conductance to a source at its value, as
    /// QSPICE does, instead of pinning it; the circuit then solves as one
    /// with those resistors in it. A `.IC` between two nodes stays pinned.
    pub(in crate::engine) fn solve_nonlinear_holding_initial_conditions_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_conditions: &[StartupVoltageConstraint],
        hints: &StartupVoltageHints,
        tie_conductance: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let mut seed = vec![0.0; circuit.matrix_size()];
        if hints.has_nodesets {
            match Self::with_nodeset_phase(circuit, true, |circuit| {
                self.solve_nodeset_held_startup(
                    circuit,
                    matrix,
                    &seed,
                    &hints.constraints,
                    HeldStartup::Dc,
                    abort,
                )
            }) {
                Ok(nodeset_solution) => seed = nodeset_solution,
                Err(err) if Self::is_recoverable_startup_error(&err) => {
                    if hints.constraints.is_empty() {
                        log::debug!(
                            "NODESET-constrained DC startup did not converge: {err}; holding the .IC nodes from the zero seed."
                        );
                    } else {
                        Self::warn_nodesets_not_held(circuit, &hints.constraints, &err);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        let Some(conductance) = tie_conductance else {
            return self.solve_nonlinear_dc_startup_with_constraints_and_abort(
                circuit,
                matrix,
                &seed,
                initial_conditions,
                abort,
            );
        };
        let (tied, pinned): (Vec<_>, Vec<_>) = initial_conditions
            .iter()
            .copied()
            .partition(|constraint| constraint.negative == 0);
        Self::seed_node_voltage_hints(circuit, &mut seed, &tied);
        let node_count = circuit.num_nodes();
        circuit.dc_initial_condition_ties = tied
            .iter()
            .filter(|constraint| {
                constraint.voltage.is_finite()
                    && constraint.positive > 0
                    && constraint.positive <= node_count
            })
            .map(|constraint| (constraint.positive - 1, conductance, constraint.voltage))
            .collect();
        let result = self.solve_nonlinear_dc_startup_with_constraints_and_abort(
            circuit, matrix, &seed, &pinned, abort,
        );
        circuit.dc_initial_condition_ties.clear();
        result
    }

    /// The nodeset qualifier belongs to the temporary model/authored nodeset
    /// interval, not the generic constrained Newton solver (also used for
    /// hard `.IC` clamps and heuristic seeds). Restore equilibrium after
    /// either outcome; a restoration error must also reach the caller.
    fn with_nodeset_phase<T>(
        circuit: &mut CircuitData,
        active: bool,
        solve: impl FnOnce(&mut CircuitData) -> Result<T, SimulationError>,
    ) -> Result<T, SimulationError> {
        use rspice_veriloga_runtime::AnalogAnalysisPhase;
        if !active {
            return solve(circuit);
        }
        let result = circuit
            .set_veriloga_analysis_phase(AnalogAnalysisPhase::Nodeset)
            .map_err(SimulationError::Circuit)
            .and_then(|()| solve(circuit));
        circuit
            .set_veriloga_analysis_phase(AnalogAnalysisPhase::Equilibrium)
            .map_err(SimulationError::Circuit)?;
        result
    }

    /// Conductance ngspice's `cktload.c` clamps a constrained node with when
    /// the node's row still carries a branch current.
    const NODE_VOLTAGE_CLAMP_CONDUCTANCE: Value = 1.0e10;

    fn apply_node_voltage_constraints(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        node_hints: &[StartupVoltageConstraint],
    ) -> Result<(), SimulationError> {
        Self::apply_node_voltage_constraints_at(circuit, matrix, rhs, node_hints, &[], false)
    }

    fn apply_node_voltage_correction_constraints(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        node_hints: &[StartupVoltageConstraint],
        reference_solution: &[Value],
    ) -> Result<(), SimulationError> {
        Self::apply_node_voltage_constraints_at(
            circuit,
            matrix,
            rhs,
            node_hints,
            reference_solution,
            true,
        )
    }

    pub(in crate::engine::convergence) fn apply_node_voltage_constraints_at(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        node_hints: &[StartupVoltageConstraint],
        reference_solution: &[Value],
        correction: bool,
    ) -> Result<(), SimulationError> {
        let node_count = circuit.num_nodes();
        let rows = rhs.len();
        let held = |node: usize| node > 0 && node <= node_count && node <= rows;
        let usable = |constraint: &StartupVoltageConstraint| {
            constraint.voltage.is_finite()
                && held(constraint.positive)
                && (constraint.negative == 0 || held(constraint.negative))
        };
        let floating: Vec<StartupVoltageConstraint> = node_hints
            .iter()
            .copied()
            .filter(|constraint| {
                constraint.negative != 0
                    && constraint.negative != constraint.positive
                    && usable(constraint)
            })
            .collect();
        if !floating.is_empty() {
            let grounded: std::collections::HashMap<usize, Value> = node_hints
                .iter()
                .filter(|constraint| constraint.negative == 0 && usable(constraint))
                .map(|constraint| (constraint.positive, constraint.voltage))
                .collect();
            let mut held_groups = Ok(());
            Self::visit_startup_components(&floating, |group| {
                if held_groups.is_err() {
                    return;
                }
                // Ground holding any node of a group holds all of them, as
                // the reduced constraints do; only a group no ground touches
                // keeps a current balance of its own.
                let ground_offset = group.iter().find_map(|&(node, potential)| {
                    grounded.get(&node).map(|&voltage| voltage - potential)
                });
                held_groups = match ground_offset {
                    Some(offset) => group
                        .iter()
                        .filter(|(node, _)| !grounded.contains_key(node))
                        .try_for_each(|&(node, potential)| {
                            Self::clamp_node_row(
                                circuit,
                                matrix,
                                rhs,
                                (node, 0, offset + potential),
                                reference_solution,
                                correction,
                            )
                        }),
                    None => Self::hold_floating_group(
                        circuit,
                        matrix,
                        rhs,
                        group,
                        reference_solution,
                        correction,
                    ),
                };
            });
            held_groups?;
        }
        // Ground takes the current of a node held against it, as it would an
        // ideal source's, so the node's own row simply becomes the clamp.
        for constraint in node_hints {
            if constraint.negative == 0 && usable(constraint) {
                Self::clamp_node_row(
                    circuit,
                    matrix,
                    rhs,
                    (constraint.positive, 0, constraint.voltage),
                    reference_solution,
                    correction,
                )?;
            }
        }
        Ok(())
    }

    /// Hold a group of nodes no ground touches at their authored differences,
    /// as ideal sources between them would. One node's row, the keeper's,
    /// takes the sum of the group's current balances, and every other row
    /// becomes that node's difference from the keeper. Replacing each row
    /// alone dropped the current the held difference carries: `V1 in 0 1`,
    /// `R1 in a 1k`, `R2 b 0 1k` with `.IC V(a,b)=0.25` started at 1 V and
    /// 0.75 V, with 0.75 mA leaving through R2 and none arriving through R1.
    /// QSPICE and LTspice start it at 0.625 V and 0.375 V, as a 0.25 V source
    /// between a and b does.
    ///
    /// The keeper is the group's first node unless that row carries no ideal
    /// branch current and another row does: that row keeps the sum, so its
    /// branch equation still decides the branch current.
    /// [`Self::reserve_floating_startup_groups`] reserved every position.
    fn hold_floating_group(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        group: &[(usize, Value)],
        reference_solution: &[Value],
        correction: bool,
    ) -> Result<(), SimulationError> {
        let first_current_column = circuit.num_nodes();
        let carries_branch =
            |node: usize| matrix.row_has_position_from(node - 1, first_current_column);
        let (keeper, keeper_potential) = if carries_branch(group[0].0) {
            group[0]
        } else {
            group
                .iter()
                .copied()
                .find(|&(node, _)| carries_branch(node))
                .unwrap_or(group[0])
        };
        for &(node, potential) in group {
            if node == keeper {
                continue;
            }
            matrix
                .add_row_into(node - 1, keeper - 1)
                .map_err(SimulationError::Solver)?;
            rhs[keeper - 1] += rhs[node - 1];
            Self::clamp_node_row(
                circuit,
                matrix,
                rhs,
                (node, keeper, potential - keeper_potential),
                reference_solution,
                correction,
            )?;
        }
        Ok(())
    }

    /// Replace `node`'s row with `V(node) - V(reference) = voltage`, the
    /// reference's own column carrying its part, so the solve meets the
    /// difference exactly rather than from the reference's last value. See
    /// [`StaticMatrix::force_voltage_clamp_row`] for a row that carries a
    /// branch current.
    fn clamp_node_row(
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        (node, reference, voltage): (usize, usize, Value),
        reference_solution: &[Value],
        correction: bool,
    ) -> Result<(), SimulationError> {
        let first_current_column = circuit.num_nodes();
        let row = node - 1;
        if circuit.winding_bias_ties.binary_search(&node).is_ok() {
            // The bias short fixes the voltage. Leave the circuit KCL
            // intact and drive only this conflicting IC through 1 mOhm.
            // For a floating difference the keeper already holds both
            // KCL rows, so the two ends of the tie cancel in that sum.
            let g = crate::engine::core::QSPICE_INITIAL_CONDITION_TIE;
            matrix
                .try_add(row, row, g)
                .map_err(SimulationError::Solver)?;
            if reference != 0 {
                matrix
                    .try_add(row, reference - 1, -g)
                    .map_err(SimulationError::Solver)?;
            }
            let delta = if correction {
                let other = if reference == 0 {
                    0.
                } else {
                    reference_solution[reference - 1]
                };
                voltage + other - reference_solution[row]
            } else {
                voltage
            };
            rhs[row] += g * delta;
            return Ok(());
        }
        let diagonal = matrix
            .force_voltage_clamp_row(
                row,
                first_current_column,
                Self::NODE_VOLTAGE_CLAMP_CONDUCTANCE,
            )
            .map_err(SimulationError::Solver)?;
        if reference != 0 {
            matrix
                .try_add(row, reference - 1, -diagonal)
                .map_err(SimulationError::Solver)?;
        }
        rhs[row] = if correction {
            let reference_voltage = if reference == 0 {
                0.
            } else {
                reference_solution[reference - 1]
            };
            diagonal * (reference_voltage + voltage - reference_solution[row])
                - matrix.row_product_from_column(row, first_current_column, reference_solution)?
        } else {
            diagonal * voltage
        };
        Ok(())
    }

    /// Whether a clamped row actually pins its node's voltage.
    ///
    /// A node whose row also carries a branch current keeps that branch's own
    /// equation, and an ideal source on it simply outvotes the clamp — ngspice
    /// reports the source's voltage there, not the authored one. Only a row
    /// that became an exact identity pins the node, so only that value may be
    /// written back onto a solve.
    fn node_voltage_constraint_pins_node(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        node_id: usize,
    ) -> bool {
        let first_current_column = circuit.num_nodes();
        node_id > 0
            && node_id <= first_current_column
            && circuit.winding_bias_ties.binary_search(&node_id).is_err()
            && !matrix.row_has_position_from(node_id - 1, first_current_column)
    }

    /// Choose the constraint terminal whose KCL row can safely become the
    /// temporary startup equation. A terminal carrying an ideal branch
    /// current remains the reference when the opposite terminal has an
    /// ordinary nodal row, preserving both the authored difference and the
    /// ideal source equation.
    pub(in crate::engine) fn startup_constraint_clamp_orientation(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        constraint: &StartupVoltageConstraint,
    ) -> (usize, usize, Value) {
        let first_current_column = circuit.num_nodes();
        let positive_has_branch = constraint.positive > 0
            && matrix.row_has_position_from(constraint.positive - 1, first_current_column);
        let negative_has_branch = constraint.negative > 0
            && matrix.row_has_position_from(constraint.negative - 1, first_current_column);
        if positive_has_branch && constraint.negative > 0 && !negative_has_branch {
            (
                constraint.negative,
                constraint.positive,
                -constraint.voltage,
            )
        } else {
            (constraint.positive, constraint.negative, constraint.voltage)
        }
    }

    fn enforce_node_voltage_hints(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        solution: &mut [Value],
        node_hints: &[StartupVoltageConstraint],
    ) {
        for constraint in node_hints {
            let (node_id, reference_id, voltage) =
                Self::startup_constraint_clamp_orientation(circuit, matrix, constraint);
            if !constraint.voltage.is_finite()
                || !Self::node_voltage_constraint_pins_node(circuit, matrix, node_id)
            {
                continue;
            }
            let reference = if reference_id == 0 {
                0.0
            } else {
                solution.get(reference_id - 1).copied().unwrap_or(0.0)
            };
            if let Some(slot) = solution.get_mut(node_id - 1) {
                *slot = reference + voltage;
            }
        }
    }

    /// Seed a starting guess at the authored values.
    ///
    /// Unlike [`Self::enforce_node_voltage_hints`] this touches a guess rather
    /// than a solve, so it applies to every hinted node: an outvoted clamp
    /// still makes a reasonable place to start Newton.
    fn seed_node_voltage_hints(
        circuit: &CircuitData,
        solution: &mut [Value],
        node_hints: &[StartupVoltageConstraint],
    ) {
        for constraint in node_hints {
            let node_id = constraint.positive;
            if !constraint.voltage.is_finite()
                || node_id == 0
                || node_id > circuit.num_nodes()
                || constraint.negative > circuit.num_nodes()
            {
                continue;
            }
            let reference = if constraint.negative == 0 {
                0.0
            } else {
                solution
                    .get(constraint.negative - 1)
                    .copied()
                    .unwrap_or(0.0)
            };
            if let Some(slot) = solution.get_mut(node_id - 1) {
                *slot = reference + constraint.voltage;
            }
        }
    }

    fn constrained_dc_residual_converged(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        node_hints: &[StartupVoltageConstraint],
        nodal_gmin: Value,
    ) -> Result<bool, SimulationError> {
        let snapshot = circuit.nonlinear_state_snapshot();
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        let junction_gmin =
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target);
        let result = matrix.with_probe_values(|probe, rhs| -> Result<bool, SimulationError> {
            Self::stamp_nodal_gmin_stage(circuit, probe, nodal_gmin, gmin_floor);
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
                    junction_gmin,
                },
                true,
                &mut correction_rhs,
            )?;
            if self.requires_operating_point_correction_form(circuit) {
                Self::apply_node_voltage_correction_constraints(
                    circuit, probe, rhs, node_hints, solution,
                )?;
                return Ok(self.direct_probe_correction_converged(circuit, probe, solution, rhs));
            }
            Self::apply_node_voltage_constraints(circuit, probe, rhs, node_hints)?;
            Ok(self.residual_probe_fixed_point_converged(circuit, probe, solution, rhs))
        });
        circuit.restore_nonlinear_state(snapshot);
        result
    }

    fn constrained_transient_op_residual_converged(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        time: Value,
        node_hints: &[StartupVoltageConstraint],
        conductances: TransientOpConductances,
    ) -> Result<bool, SimulationError> {
        let TransientOpConductances {
            nodal_gmin,
            junction_gmin,
            use_transient_current_seed,
        } = conductances;
        let snapshot = circuit.nonlinear_state_snapshot();
        let result = matrix.with_probe_values(|probe, rhs| -> Result<bool, SimulationError> {
            circuit.refresh_jiles_atherton_inductances(solution);
            let currents = if use_transient_current_seed {
                Self::stamp_transient_current_seed_linear(
                    circuit, probe, rhs, time, nodal_gmin, false,
                )
            } else {
                Self::stamp_transient_operating_point_linear(
                    circuit, probe, rhs, time, nodal_gmin, false,
                )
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
            if self.requires_operating_point_correction_form(circuit) {
                Self::apply_node_voltage_correction_constraints(
                    circuit, probe, rhs, node_hints, solution,
                )?;
                return Ok(self.direct_probe_correction_converged(circuit, probe, solution, rhs));
            }
            Self::apply_node_voltage_constraints(circuit, probe, rhs, node_hints)?;
            Ok(self.residual_probe_fixed_point_converged(circuit, probe, solution, rhs))
        });
        circuit.restore_nonlinear_state(snapshot);
        result
    }

    pub(in crate::engine) fn solve_nonlinear_dc_startup_with_constraints_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        node_hints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        self.solve_constrained_dc_stage(
            circuit,
            matrix,
            initial_guess,
            node_hints,
            ConstrainedStage {
                nodal_gmin: None,
                max_iterations: self.continuation_iteration_budget(1, 64),
            },
            abort,
        )
        .map(|(solution, _)| solution)
    }

    /// The `.NODESET`-held startup: each held node pinned, from `seed`, as
    /// [`Self::solve_nonlinear_dc_startup_with_constraints_and_abort`]
    /// solves it, and when Newton does not converge there, the same held
    /// system under a GMIN walk: a conductance from every node to ground
    /// steps down from 1e4 S, where it outweighs every device's gain and the
    /// held system has one solution Newton finds, to the device GMIN with
    /// ngspice's `dynamic_gmin` strides (`cktop.c`), each stage starting
    /// where the last converged, and one solve closes on the nodal floor.
    /// The operating point is then solved free from that held point.
    ///
    /// The references release the nodesets before their walks go far.
    /// ngspice pins them (`cktload.c`) only in the `MODEINITJCT` and
    /// `MODEINITFIX` iterations that open `dynamic_gmin`'s first stage, at
    /// 1e-3 S. Xyce's `gminSteppingSolve` solves the held system once,
    /// without its stepping conductance (`nodesetCont1`,
    /// N_NLS_NOX_Interface.C), and steps from 1e4 S with the circuit free.
    /// At 1e-3 S a latch with a loop gain of 100 is still bistable and its
    /// held Newton cycles; ngspice reaches the nodeset's state there only
    /// because its diagonal GMIN, added after the pinned row, moves the held
    /// node off its value and breaks the cycle. Holding the nodesets from
    /// 1e4 S down tracks the one held solution to the floor.
    fn solve_nodeset_held_startup(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        seed: &[Value],
        held: &[StartupVoltageConstraint],
        kind: HeldStartup,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        use super::continuation::{GminWalk, MAX_GMIN_ATTEMPTS, MAX_GMIN_STEP_DECADES};
        // One factor above the first stage, which is Xyce's GMIN-stepping
        // start (`gminSteppingSolve`: 10^4 S).
        const HELD_WALK_START: Value = 1.0e5;

        let stage = |engine: &Self,
                     circuit: &mut CircuitData,
                     matrix: &mut StaticMatrix,
                     guess: &[Value],
                     stage: ConstrainedStage| match kind {
            HeldStartup::Dc => {
                engine.solve_constrained_dc_stage(circuit, matrix, guess, held, stage, abort)
            }
            HeldStartup::Transient { time } => engine
                .solve_transient_op_held_stage(circuit, matrix, time, guess, held, stage, abort),
        };
        let direct = stage(
            self,
            circuit,
            matrix,
            seed,
            ConstrainedStage {
                nodal_gmin: None,
                max_iterations: self.continuation_iteration_budget(1, 64),
            },
        )
        .map(|(solution, _)| solution);
        match direct {
            Err(error) if Self::is_recoverable_startup_error(&error) && !held.is_empty() => {
                log::debug!(
                    "NODESET-held DC startup did not converge: {error}; stepping GMIN with the nodesets held."
                );
            }
            other => return other,
        }
        let floor = match kind {
            HeldStartup::Dc => self.dc_nodal_gmin_floor(circuit),
            HeldStartup::Transient { .. } => {
                self.transient_operating_point_nodal_gmin_floor(circuit)
            }
        };
        let walk_end = self
            .config
            .convergence_config
            .junction_gmin_target
            .max(0.0)
            .max(floor);
        let itl2 = self.config.dc_transfer_max_iterations.max(1);
        let stage_budget = self.gmin_stage_newton_budget();
        let mut solution = Self::sanitize_initial_guess(seed, circuit.matrix_size());
        let mut accepted = HELD_WALK_START;
        let mut stride = MAX_GMIN_STEP_DECADES;
        let mut attempts = 0usize;
        while accepted > walk_end {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (target, next_stride) = GminWalk::Dynamic.next_stage(accepted, walk_end, stride);
            stride = next_stride;
            if attempts >= MAX_GMIN_ATTEMPTS || target >= accepted {
                return Err(SimulationError::ConvergenceFailed(attempts));
            }
            attempts += 1;
            let accepted_state = circuit.nonlinear_state_snapshot();
            match stage(
                self,
                circuit,
                matrix,
                &solution,
                ConstrainedStage {
                    nodal_gmin: Some(target),
                    max_iterations: stage_budget,
                },
            ) {
                Ok((candidate, used)) => {
                    solution = candidate;
                    accepted = target;
                    stride = GminWalk::Dynamic.stride_after_success(stride, used, itl2);
                }
                Err(error) if Self::is_recoverable_startup_error(&error) => {
                    circuit.restore_nonlinear_state(accepted_state);
                    stride = GminWalk::stride_after_failure(stride).ok_or(error)?;
                }
                Err(error) => return Err(error),
            }
        }
        stage(
            self,
            circuit,
            matrix,
            &solution,
            ConstrainedStage {
                nodal_gmin: None,
                max_iterations: self.dc_direct_newton_budget(),
            },
        )
        .map(|(solution, _)| solution)
    }

    /// Warn that the held startup could not hold `held` (the nodesets, and
    /// any `.IC` the operating point holds with them), naming each node and
    /// the voltage it was to be held at.
    fn warn_nodesets_not_held(
        circuit: &CircuitData,
        held: &[StartupVoltageConstraint],
        error: &SimulationError,
    ) {
        let name = |node: usize| circuit.node_name_by_id(node).unwrap_or("?").to_owned();
        let held = held
            .iter()
            .map(|constraint| {
                if constraint.negative == 0 {
                    format!("V({})={}", name(constraint.positive), constraint.voltage)
                } else {
                    format!(
                        "V({},{})={}",
                        name(constraint.positive),
                        name(constraint.negative),
                        constraint.voltage
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        log::warn!(
            "The .NODESET/.IC startup could not hold {held} ({error}); the operating point is solved from its starting guess"
        );
    }

    /// One held solve: Newton with each of `node_hints` pinned, at the
    /// nodal conductance `stage.nodal_gmin` (the floor when `None`). Returns
    /// the solution and the iterations it took.
    fn solve_constrained_dc_stage(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: &[Value],
        node_hints: &[StartupVoltageConstraint],
        stage: ConstrainedStage,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, usize), SimulationError> {
        let size = circuit.matrix_size();
        let node_count = circuit.num_nodes().min(size);
        let mut solution = Self::sanitize_initial_guess(initial_guess, size);
        Self::seed_node_voltage_hints(circuit, &mut solution, node_hints);
        let accepted_reference = solution.clone();
        self.prime_operating_point_seed(circuit, &solution, 0.0, crate::xspice::AnalysisType::DcOp);

        let mut rhs = vec![0.0; size];
        let mut new_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        let solve_denominator_floors = Self::dc_solve_denominator_floors(circuit, size);
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        let nodal_gmin = stage.nodal_gmin.unwrap_or(gmin_floor);
        let max_iterations = stage.max_iterations;
        let mut refines_solve = false;

        for iteration in 0..max_iterations {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            matrix.clear_values();
            rhs.fill(0.0);
            Self::stamp_nodal_gmin_stage(circuit, matrix, nodal_gmin, gmin_floor);
            let currents = circuit.stamp_dc_bias(matrix, &mut rhs, 1.);
            self.try_stamp_operating_point_newton_system(
                circuit,
                matrix,
                (&mut rhs, currents),
                OperatingPointProbe {
                    solution: &solution,
                    time: 0.0,
                    analysis: crate::xspice::AnalysisType::DcOp,
                    junction_gmin: self
                        .effective_device_junction_gmin(self.config.convergence_config.gmin_target),
                },
                false,
                &mut correction_rhs,
            )?;
            if nodal_gmin <= gmin_floor {
                Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, gmin_floor)?;
            }
            Self::apply_node_voltage_constraints_at(
                circuit,
                matrix,
                &mut rhs,
                node_hints,
                &solution,
                uses_direct_correction,
            )?;
            if uses_direct_correction {
                Self::solve_direct_dc_correction(
                    matrix,
                    &rhs,
                    solve_denominator_floors.as_deref(),
                    &solution,
                    &mut new_solution,
                    DcSolve::NewtonIteration,
                )?;
            } else {
                Self::solve_dc_linearization_system(
                    matrix,
                    &rhs,
                    solve_denominator_floors.as_deref(),
                    &mut new_solution,
                    DcSolve::NewtonIteration,
                )?;
                if refines_solve {
                    self.refine_newton_solution(circuit, matrix, &rhs, &mut new_solution);
                }
            }
            Self::reset_nonfinite_values(&mut new_solution);
            Self::enforce_node_voltage_hints(circuit, matrix, &mut new_solution, node_hints);

            let voltage_converged =
                self.dc_newton_update_convergence_met(
                    &solution,
                    &new_solution,
                    &accepted_reference,
                    node_count,
                    iteration,
                ) && self.nature_update_converged(circuit, &solution, &new_solution);
            self.update_device_states_for_dc(circuit, matrix.team(), &new_solution);
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            let nonlinear_residual_converged = voltage_converged
                && device_converged
                && self.constrained_dc_residual_converged(
                    circuit,
                    matrix,
                    &new_solution,
                    node_hints,
                    nodal_gmin,
                )?;
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;

            std::mem::swap(&mut solution, &mut new_solution);
            if voltage_converged && device_converged && nonlinear_residual_converged {
                return Ok((solution, iteration + 1));
            }
        }

        Err(SimulationError::ConvergenceFailed(max_iterations))
    }

    /// Solve a nonlinear circuit using Newton-Raphson iteration with optional initial guess
    ///
    /// # Arguments
    /// * `circuit` - Circuit data with nonlinear devices
    /// * `matrix` - Sparse matrix structure for MNA
    /// * `initial_guess` - Optional initial solution vector (e.g., from previous DC sweep point)
    ///
    /// Using a good initial guess (like the previous sweep point solution) significantly
    /// improves convergence speed and robustness for nonlinear circuits.
    ///
    /// # Returns
    /// The converged solution vector, or error if Newton-Raphson fails to converge.
    pub(crate) fn solve_nonlinear_with_guess_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: Option<&[Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        self.solve_operating_point_newton(
            circuit,
            matrix,
            initial_guess,
            NoGainProjection::Projected,
            abort,
        )
    }

    fn solve_operating_point_newton(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: Option<&[Value]>,
        projection: NoGainProjection,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let entry_state =
            (!matrix.extends_unsettled_solves()).then(|| circuit.nonlinear_state_snapshot());
        let misses = matrix.newton_certificate_misses().count;
        let mut stalled = false;
        let mut solved = self.solve_nonlinear_with_guess_unchecked(
            circuit,
            matrix,
            initial_guess,
            projection,
            abort,
            &mut stalled,
        );
        // Rounding stops every stage of every aid alike. A conductance whose
        // rounding exceeds everything else at its nodes leaves the system
        // singular in working precision. One that does not still moves a node
        // held by picosiemens, between two blocked junctions say, by more
        // than its correction may be, so Newton stalls on an iterate that has
        // settled. The stamps' exact sums may hold what was rounded away.
        if let Some(entry_state) = entry_state
            && solved
                .as_ref()
                .is_err_and(Self::is_recoverable_startup_error)
            && (stalled
                || matrix.found_singular_system()
                || matrix.newton_certificate_misses().count > misses)
        {
            log::info!(
                "The operating point was not found in working precision. It is solved again in extended precision."
            );
            matrix.extend_unsettled_solves();
            circuit.restore_nonlinear_state(entry_state);
            solved = self.solve_nonlinear_with_guess_unchecked(
                circuit,
                matrix,
                initial_guess,
                projection,
                abort,
                &mut stalled,
            );
        }
        let solution = solved.map_err(|error| match error {
            SimulationError::ContinuationFailed(mut failure)
                if failure.cause.is_none() && matrix.found_singular_system() =>
            {
                failure.cause = overwhelming_conductance(circuit, matrix);
                SimulationError::ContinuationFailed(failure)
            }
            error => error,
        })?;
        self.check_settled_compact_model_private_nodes(circuit, &solution)?;
        Ok(solution)
    }

    /// Xyce's `NONLIN CONTINUATION` modes (N_NLS_NOX_Interface.C, `solve`):
    /// the named homotopy runs first, in place of the direct Newton solve.
    ///
    /// - `SOURCESTEP` ramps every source together with Xyce's LOCA
    ///   natural-parameter policy. `SOURCESTEP2` ramps them one at a time to
    ///   the same full-strength circuit and takes the same walk here.
    /// - `GMIN` (and a natural continuation on `GSTEPPING`) is the nodal
    ///   GMIN homotopy, which ends on the circuit's own equations as
    ///   RSpice's dynamic GMIN walk does.
    /// - `PSEUDO` is pseudo-transient continuation closed by a Newton solve
    ///   of the unmodified circuit.
    /// - `MOS` deforms Xyce's MOSFET equations (gain, then nonlinearity)
    ///   toward the same unmodified circuit, and `NATURAL` on a device
    ///   parameter ends at that parameter's maximum; neither has its own
    ///   rung here, so both solve the deck as written with the standard
    ///   ladder.
    ///
    /// An aid that fails hands over to the standard solve instead of failing
    /// the run: every rung answers only with the unmodified circuit's
    /// operating point, so the order changes how it is found, not which
    /// circuit is solved.
    fn explicit_continuation_solve(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        seed: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        use crate::config::NonlinearContinuationMode as Mode;
        let attempt = match self.config.convergence_config.nonlinear_continuation {
            Some(Mode::SimultaneousSourceStep | Mode::SequentialSourceStep) => self
                .source_stepping_nonlinear_with_policy_and_abort(
                    circuit,
                    matrix,
                    seed,
                    SourceContinuationPolicy::XYCE_SIMULTANEOUS,
                    abort,
                ),
            Some(Mode::Gmin) => {
                self.gmin_stepping_nonlinear_with_abort(circuit, matrix, seed, abort)
            }
            Some(Mode::PseudoTransient) => {
                self.pseudo_transient_nonlinear_with_guess_and_abort(circuit, matrix, seed, abort)
            }
            Some(Mode::Standard | Mode::Natural | Mode::Mosfet) | None => return Ok(None),
        };
        match attempt {
            Ok(solved) => Ok(Some(solved)),
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(error) if Self::is_recoverable_startup_error(&error) => {
                log::info!(
                    "Requested nonlinear continuation failed ({error}); solving with the standard operating-point ladder."
                );
                self.prime_operating_point_seed(
                    circuit,
                    seed,
                    0.0,
                    crate::xspice::AnalysisType::DcOp,
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// ngspice's direct solve and the last stage of its GMIN stepping run at
    /// CKTdiagGmin = CKTgshunt, zero unless the deck sets RSHUNT (niiter.c,
    /// cktop.c), and Xyce's operating-point solve adds no nodal shunt, where
    /// RSpice keeps a GMIN floor from every node to ground. The
    /// operating-point solve runs without the floor first, unless the deck
    /// asks for a continuation.
    pub(in crate::engine::convergence) fn tries_zero_dc_nodal_floor(
        &self,
        circuit: &CircuitData,
    ) -> bool {
        self.config
            .convergence_config
            .nonlinear_continuation
            .is_none()
            && !circuit.zero_dc_nodal_floor
            && !circuit.dc_nodal_floor_retained
            && self.dc_nodal_gmin_floor(circuit) > 0.0
    }

    /// The operating-point solve without the nodal floor: the direct solve,
    /// and the aids if it does not converge. A singular direct system warns
    /// as ngspice's does, naming the unconstrained node (niiter.c). When the
    /// solve fails, it runs again at the floor, as before, and the circuit
    /// keeps the floor from then on.
    fn solve_at_zero_dc_nodal_floor(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: Option<&[Value]>,
        projection: NoGainProjection,
        abort: &dyn AbortSignal,
        stalled: &mut bool,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        self.attempt_at_zero_dc_nodal_floor(circuit, matrix, abort, &mut |circuit, matrix| {
            self.solve_nonlinear_with_guess_unchecked(
                circuit,
                matrix,
                initial_guess,
                projection,
                abort,
                stalled,
            )
        })
    }

    /// Run an operating-point solve without the nodal floor first, where the
    /// DC operating point does ([`Self::tries_zero_dc_nodal_floor`]), and at
    /// the floor when that fails: the transient's own operating point at
    /// t = 0 follows the DC operating point's policy, as ngspice finds both
    /// with the one CKTop at CKTdiagGmin = CKTgshunt.
    pub(in crate::engine) fn solve_without_the_nodal_floor_first<T>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        abort: &dyn AbortSignal,
        mut solve: impl FnMut(&mut CircuitData, &mut StaticMatrix) -> Result<T, SimulationError>,
    ) -> Result<T, SimulationError> {
        if self.tries_zero_dc_nodal_floor(circuit)
            && let Some(solved) =
                self.attempt_at_zero_dc_nodal_floor(circuit, matrix, abort, &mut solve)?
        {
            return Ok(solved);
        }
        solve(circuit, matrix)
    }

    /// `solve` without the nodal floor; `None` when it failed and the circuit
    /// keeps the floor from then on. A singular system first holds each node
    /// the ground-path walk proves has no DC path
    /// ([`Self::hold_nodes_without_dc_path`]) and runs again.
    fn attempt_at_zero_dc_nodal_floor<T>(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        abort: &dyn AbortSignal,
        solve: &mut impl FnMut(&mut CircuitData, &mut StaticMatrix) -> Result<T, SimulationError>,
    ) -> Result<Option<T>, SimulationError> {
        let entry_private_nodes = circuit.compact_model_private_nodes.clone();
        let entry_settled_nodes = circuit.settled_compact_model_private_nodes.clone();
        let entry_islands = circuit.floating_compact_model_islands.clone();
        let entry_terminal_nets = circuit.settled_compact_model_terminal_nets.clone();
        loop {
            let entry_state = circuit.nonlinear_state_snapshot();
            circuit.zero_dc_nodal_floor = true;
            let attempt = solve(circuit, matrix);
            circuit.zero_dc_nodal_floor = false;
            let error = match attempt {
                Ok(solved) => return Ok(Some(solved)),
                Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                Err(_) if abort.is_aborted() => return Err(SimulationError::Aborted),
                Err(error) => error,
            };
            circuit.restore_nonlinear_state(entry_state);
            // The next attempt's own first assembly decides again which
            // private nodes settle and which it refuses by name.
            circuit
                .compact_model_private_nodes
                .clone_from(&entry_private_nodes);
            circuit
                .settled_compact_model_private_nodes
                .clone_from(&entry_settled_nodes);
            circuit
                .floating_compact_model_islands
                .clone_from(&entry_islands);
            circuit
                .settled_compact_model_terminal_nets
                .clone_from(&entry_terminal_nets);
            if !self.hold_nodes_without_dc_path(circuit, matrix, &error) {
                self.retain_dc_nodal_floor(circuit, matrix, &error);
                return Ok(None);
            }
        }
    }

    /// Hold through GMIN, alone, each node a singular floor-free system
    /// leaves without a DC path; `false` when there is none to hold, and the
    /// solve goes back to the floor on every node.
    ///
    /// Such a node is one the deck's DC ground-path walk proves floating
    /// (`CircuitData::dc_floating_component_for_matrix_row`) whose row the
    /// system leaves empty (only capacitors reach it) or whose column it
    /// leaves empty (what reaches it is a controlled current its own voltage
    /// does not set), or one reference of a proven common-mode nullspace.
    /// Nothing fixes its voltage, so the system is singular. A
    /// node with a path whose conductances cancel is not one: its system has
    /// no solution, and holding it would answer for another circuit.
    /// Spectre installs GMIN on a node with no DC path alone
    /// ("Gmin installed to provide path"); ngspice's GMIN stepping warns
    /// "singular matrix" and leaves the node where its last stage put it.
    /// Holding it alone leaves every node that has a path without the floor,
    /// where the floor on every node pulls each one only leakage holds. The
    /// node keeps GMIN from then on, in every assembly that stamps no floor.
    fn hold_nodes_without_dc_path(
        &self,
        circuit: &mut CircuitData,
        matrix: &StaticMatrix,
        error: &SimulationError,
    ) -> bool {
        if !matches!(error, SimulationError::Solver(SolverError::SingularMatrix))
            || circuit.settled_node_gmin == 0.0
        {
            return false;
        }
        let candidates = Self::nodes_proven_without_dc_path(circuit);
        let mut unconstrained = Vec::new();
        let mut groups = Vec::new();
        for row in candidates {
            if matrix.row_is_deficient(row) || matrix.column_is_deficient(row) {
                unconstrained.push(row);
            } else if let Some(group) = circuit.dc_floating_component_for_matrix_row(row)
                && circuit.dc_floating_component_nodes[group].len() > 1
            {
                groups.push((group, row));
            }
        }
        if !groups.is_empty() {
            // An isolated resistor or an ideal source between two floating
            // nodes has no empty row or column. A simultaneous translation
            // of the group's potentials must be in the nullspace, including
            // all external equations (feedback may set its common mode).
            // Test the grouped column sums in one pass over the CSC entries.
            // Diagonal accumulation can round a resistive Laplacian away
            // from an exact zero row sum. Remove its known translation-
            // invariant stamps entry by entry before testing the remainder.
            // A tolerance relative to the largest conductance would also
            // discard real weak feedback. Leave all external equations in
            // the test, however small their coefficients.
            let mut laplacian = rustc_hash::FxHashMap::default();
            for (stamp, &g) in circuit
                .resistors
                .stamps
                .iter()
                .zip(&circuit.resistors.conductances)
            {
                let (Some(p), Some(n)) = (stamp.pp.row.checked_sub(1), stamp.nn.row.checked_sub(1))
                else {
                    continue;
                };
                if p != n
                    && let Some(group) = circuit.dc_floating_component_for_matrix_row(p)
                    && circuit.dc_floating_component_for_matrix_row(n) == Some(group)
                {
                    for (row, col, value) in [(p, p, g), (n, n, g), (p, n, -g), (n, p, -g)] {
                        *laplacian.entry((row, col)).or_insert(0.) += value;
                    }
                }
            }
            let mut products = rustc_hash::FxHashMap::default();
            let mut free = vec![true; circuit.dc_floating_component_nodes.len()];
            for (row, column, value) in matrix.stored_entries() {
                if let Some(group) = circuit.dc_floating_component_for_matrix_row(column)
                    && circuit.dc_floating_component_nodes[group].len() > 1
                {
                    let (full, remainder) = products.entry((group, row)).or_insert((0., 0.));
                    *full += value;
                    *remainder += value - laplacian.get(&(row, column)).copied().unwrap_or(0.);
                }
            }
            for ((group, _), (full, remainder)) in products {
                if full != 0. && remainder != 0. {
                    free[group] = false;
                }
            }
            // Only one reference per null mode. A valid floating voltage
            // source then sees no fictitious current through two shunts.
            for (group, row) in groups {
                if std::mem::take(&mut free[group]) {
                    unconstrained.push(row);
                }
            }
        }
        Self::hold_alone_through_gmin(circuit, unconstrained)
    }

    /// Rebuild the transient references for OP, UIC and resumed runs alike.
    /// A finite positive linear companion adds a conductance between the DC
    /// components at its plates for every positive timestep. Its magnitude
    /// need never be compared with GMIN. A connected set needs at most one
    /// common-mode reference, and none if a plate reaches a grounded path.
    pub(in crate::engine) fn settle_transient_references(circuit: &mut CircuitData) {
        let count = circuit.dc_floating_component_nodes.len();
        if count == 0 || circuit.settled_node_gmin == 0.0 {
            return;
        }
        circuit.dc_floor_held_nodes.clear();
        let mut floating = Self::nodes_proven_without_dc_path(circuit);
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        if !floating.is_empty() && !circuit.capacitors.is_empty() {
            // Component zero in this forest represents all DC-grounded paths.
            let plate = |node: usize| match circuit.dc_floating_component_by_node.get(node)? {
                None => Some(0),
                Some(i) if circuit.dc_floating_component_is_certain[*i] => Some(i + 1),
                Some(_) => None,
            };
            let mut parent: Vec<_> = (0..=count).collect();
            let mut coupled = vec![false; count + 1];
            let caps = &circuit.capacitors;
            for (index, stamp) in caps.stamps.iter().enumerate() {
                let c = caps.capacitances[index];
                if c <= 0. || !c.is_finite() || caps.value_expressions[index].is_some() {
                    continue;
                }
                let (Some(a), Some(b)) = (plate(stamp.pp.row), plate(stamp.nn.row)) else {
                    continue;
                };
                if a != b {
                    coupled[a] = true;
                    coupled[b] = true;
                    let a = root(&mut parent, a);
                    let b = root(&mut parent, b);
                    parent[a.max(b)] = a.min(b);
                }
            }
            let mut held = vec![false; count + 1];
            held[0] = true;
            floating.retain(|row| {
                let Some(group) = plate(row + 1) else {
                    return true;
                };
                !coupled[group] || !std::mem::replace(&mut held[root(&mut parent, group)], true)
            });
        }
        if floating.len() > 1 {
            // Floating groups without a capacitor to another group can
            // still have a prescribed voltage difference. Two references
            // then pass a fictitious current through the voltage source.
            // Keep the first per connected linear path, leaving uncertain
            // nonlinear connections alone.
            let mut parent: Vec<_> = (0..=circuit.num_nodes()).collect();
            let mut join = |p, n| {
                if p != 0 && n != 0 && p != n {
                    let a = root(&mut parent, p);
                    let b = root(&mut parent, n);
                    parent[a.max(b)] = a.min(b);
                }
            };
            let v = &circuit.voltage_sources;
            for (&p, &n) in v.node_pos.iter().zip(&v.node_neg) {
                join(p, n);
            }
            let r = &circuit.resistors;
            for (stamp, &g) in r.stamps.iter().zip(&r.conductances) {
                if g.is_finite() && g != 0. {
                    join(stamp.pp.row, stamp.nn.row);
                }
            }
            let b = &circuit.resistor_branches;
            for (i, &r) in b.resistances.iter().enumerate() {
                if r.is_finite() {
                    join(b.node_pos[i], b.node_neg[i]);
                }
            }
            floating.retain(|row| {
                let group = root(&mut parent, row + 1);
                parent[group] = 0;
                group != 0
            });
        }
        Self::hold_alone_through_gmin(circuit, floating);
    }

    /// Settle a compact model's unconnected nodes
    /// ([`Self::settle_compact_model_private_nodes`]) for a transient that
    /// solved no operating point on this circuit, UIC or a resumed run, from
    /// one DC assembly at the state it starts from: the same nodes then take
    /// GMIN as when the run solves its operating point first. The assembly
    /// leaves the devices' state as it found it. A circuit with no private
    /// node, or one an operating point has settled, pays nothing.
    pub(in crate::engine) fn settle_compact_model_nodes_from_state(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        if circuit.settled_compact_model_private_nodes.is_some()
            || circuit.compact_model_private_nodes.is_empty()
        {
            return Ok(());
        }
        let entry_state = circuit.nonlinear_state_snapshot();
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let mut correction_rhs = Vec::new();
        matrix.clear_values();
        Self::stamp_nodal_gmin(circuit, matrix, 0.0);
        let currents = circuit.stamp_dc_bias(matrix, &mut rhs, 1.);
        let stamped = self.try_stamp_operating_point_newton_system(
            circuit,
            matrix,
            (&mut rhs, currents),
            OperatingPointProbe {
                solution,
                time: 0.0,
                analysis: crate::xspice::AnalysisType::DcOp,
                junction_gmin: self
                    .effective_device_junction_gmin(self.config.convergence_config.gmin_target),
            },
            false,
            &mut correction_rhs,
        );
        circuit.restore_nonlinear_state(entry_state);
        if let Err(error) = stamped {
            // The run's own first step meets whatever this assembly met.
            log::debug!("no DC assembly to settle compact-model nodes from: {error}");
            matrix.clear_values();
            return Ok(());
        }
        let settled = Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, 0.0);
        matrix.clear_values();
        settled
    }

    /// Rows of the nodes the DC ground-path walk proves floating
    /// (`CircuitData::dc_floating_component_for_matrix_row`) that take the
    /// nodal floor and are not held already: not a pure event net, nor a
    /// settled compact-model node, which take their own.
    fn nodes_proven_without_dc_path(circuit: &CircuitData) -> Vec<usize> {
        let settled = circuit
            .settled_compact_model_private_nodes
            .as_deref()
            .unwrap_or_default();
        if circuit.dc_floating_component_nodes.is_empty() {
            return Vec::new();
        }
        let count = circuit.num_nodes().min(circuit.matrix_size());
        // Thousands of capacitor plates can already have a local hold
        // by the time transient startup asks for the remaining rows.
        let mut skipped = vec![false; count];
        for row in settled
            .iter()
            .filter_map(|node| node.checked_sub(1))
            .chain(circuit.dc_floor_held_nodes.iter().copied())
        {
            if row < count {
                skipped[row] = true;
            }
        }
        (0..count)
            .filter(|&row| {
                !skipped[row]
                    && circuit.receives_nodal_gmin(row)
                    && circuit.dc_floating_component_for_matrix_row(row).is_some()
                    && circuit.event_only_net_kind(row + 1).is_none()
            })
            .collect()
    }

    /// Add `rows` to the nodes held alone through GMIN, naming each; `false`
    /// when there is none.
    fn hold_alone_through_gmin(circuit: &mut CircuitData, rows: Vec<usize>) -> bool {
        if rows.is_empty() {
            return false;
        }
        // The ground-path walk has already warned that each has no DC path.
        let node_names = circuit.node_names_sorted();
        for &row in &rows {
            let name = node_names.get(row).map_or("?", String::as_str);
            log::info!(
                "Node {name} has no DC path; holding it alone through GMIN = {:e} S.",
                circuit.settled_node_gmin
            );
        }
        circuit.dc_floor_held_nodes.extend(rows);
        true
    }

    /// Keep the nodal floor on a circuit whose solve without it failed.
    fn retain_dc_nodal_floor(
        &self,
        circuit: &mut CircuitData,
        matrix: &StaticMatrix,
        error: &SimulationError,
    ) {
        circuit.dc_nodal_floor_retained = true;
        // Every node takes the floor now, the held ones with the rest.
        circuit.dc_floor_held_nodes.clear();
        let floor = self.dc_nodal_gmin_floor(circuit);
        if matches!(error, SimulationError::Solver(SolverError::SingularMatrix)) {
            let node_names = circuit.node_names_sorted();
            let unconstrained: Vec<&str> = matrix
                .deficient_rows()
                .into_iter()
                .filter_map(|row| node_names.get(row).map(String::as_str))
                .collect();
            match unconstrained.first() {
                Some(node) => log::warn!("singular matrix: check node {node}"),
                None => log::warn!("singular matrix"),
            }
            log::info!("Solving the operating point with GMIN = {floor:e} S from every node.");
        } else {
            log::debug!(
                "Direct DC solve without a nodal GMIN floor failed ({error}); solving with GMIN = {floor:e} S from every node."
            );
        }
    }

    /// Whether the configured DC solve opens with exactly the direct Newton
    /// its aid-free twin runs: no Xyce continuation mode replaces that Newton
    /// with an aid, and the limit-cycle tracker, which only an aided solve
    /// keeps, does not watch a system this size.
    pub(in crate::engine) fn configured_dc_solve_opens_with_the_direct_newton(
        &self,
        circuit: &CircuitData,
    ) -> bool {
        use crate::config::NonlinearContinuationMode as Mode;
        let config = &self.config.convergence_config;
        let aids_enabled = config.source_stepping
            || config.pseudo_transient
            || config.gmin_stepping
            || config.arc_length;
        matches!(
            config.nonlinear_continuation,
            None | Some(Mode::Standard | Mode::Natural | Mode::Mosfet)
        ) && !(aids_enabled && circuit.matrix_size() <= Self::DC_LIMIT_CYCLE_MAX_TRACKED_VALUES)
    }

    /// Sets `stalled` when the direct Newton gives up on an iterate that has
    /// settled and that its residual checks keep refusing.
    fn solve_nonlinear_with_guess_unchecked(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        initial_guess: Option<&[Value]>,
        projection: NoGainProjection,
        abort: &dyn AbortSignal,
        stalled: &mut bool,
    ) -> Result<Vec<Value>, SimulationError> {
        if self.tries_zero_dc_nodal_floor(circuit)
            && let Some(solution) = self.solve_at_zero_dc_nodal_floor(
                circuit,
                matrix,
                initial_guess,
                projection,
                abort,
                stalled,
            )?
        {
            return Ok(solution);
        }
        let size = circuit.matrix_size();
        let seed_was_nonfinite = initial_guess.is_some_and(|guess| {
            let normalized = Self::normalize_initial_guess(guess, size);
            Self::has_nonfinite_values(&normalized)
        });
        // Sanitize any warm-start seed before Newton so pathological presolve
        // artifacts do not launch the iteration from non-finite values.
        let mut solution = match initial_guess {
            Some(guess) => Self::sanitize_initial_guess(guess, size),
            None => {
                let mut guess = vec![0.0; size];
                Self::apply_bjt_initial_guess_correction(&mut guess, circuit, true);
                guess
            }
        };
        if seed_was_nonfinite {
            // Sanitizing a non-finite presolve resets the vector. Reapply the
            // compact-model startup seeds afterward so a floating nonlinear
            // node does not silently fall back to the same all-zero guess.
            Self::apply_bjt_initial_guess_correction(&mut solution, circuit, true);
            Self::apply_b3soi_pd_initial_guess_correction(&mut solution, circuit);
            Self::apply_bsim4_internal_gate_initial_guess_correction(&mut solution, circuit);
            Self::apply_vbic_internal_initial_guess_correction(&mut solution, circuit);
        }
        let startup_seed = solution.clone();
        self.prime_operating_point_seed(circuit, &solution, 0.0, crate::xspice::AnalysisType::DcOp);

        if let Some(solved) = self.explicit_continuation_solve(circuit, matrix, &solution, abort)? {
            return Ok(solved);
        }
        let mut rhs = vec![0.0; size];
        let mut raw_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::new();
        let mut linearized_delta = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        let solve_denominator_floors = Self::dc_solve_denominator_floors(circuit, size);
        // Newton-Raphson iteration
        let mut damping_state = NewtonDampingState::default();
        let gmin_floor = self.dc_nodal_gmin_floor(circuit);
        let requires_conservative_nonlinear_limiting =
            circuit.requires_conservative_solution_damping();
        // ngspice's flat Newton: when junction devices replace their own
        // iterate voltages (pnjlim), the full node step IS the algorithm and
        // merit-based step shrinking livelocks turn-on (the raw residual
        // transiently rises along the convergent direction).
        let junction_owns_steps = Self::junction_limiting_owns_newton_steps(circuit)
            || self.b3soi_limiter_owns_global_damping(circuit);
        let line_searches_veriloga_steps = !requires_conservative_nonlinear_limiting
            && !junction_owns_steps
            && circuit.has_veriloga_instance_without_limiting();
        let dc_max_iterations = self.dc_direct_newton_budget();
        let mut direct_iterations = 0usize;
        let mut refines_solve = false;
        let mut residual_stall_iterations = 0usize;
        let mut smallest_correction = Value::INFINITY;
        let mut residual_stalled = false;
        let convergence_aids_enabled = {
            let config = &self.config.convergence_config;
            config.source_stepping
                || config.pseudo_transient
                || config.gmin_stepping
                || config.arc_length
        };
        let track_limit_cycles =
            convergence_aids_enabled && solution.len() <= Self::DC_LIMIT_CYCLE_MAX_TRACKED_VALUES;
        let mut recent_iterates: std::collections::VecDeque<Vec<Value>> =
            std::collections::VecDeque::with_capacity(
                Self::DC_LIMIT_CYCLE_HISTORY.min(dc_max_iterations),
            );
        let mut limit_cycle_hits = 0usize;
        let mut limit_cycle_detected = false;
        let mut direct_solver_error = None;
        let voltage_box = match projection {
            NoGainProjection::Projected => damping::NoGainVoltageBox::of(circuit),
            NoGainProjection::Unprojected => None,
        };
        let thermal_step_bound = damping::ThermalStepBound::of(circuit);
        for iteration in 0..dc_max_iterations {
            direct_iterations = iteration + 1;
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // Debug trace first few iterations
            if iteration < 5 {
                log::debug!(
                    "Newton iter {}: V = {:?}",
                    iteration,
                    solution
                        .iter()
                        .take(circuit.num_nodes())
                        .map(|v| format!("{:.2}", v))
                        .collect::<Vec<_>>()
                );
            }
            // Clear matrix and RHS for this iteration
            matrix.clear_values();
            rhs.fill(0.0);
            let node_count = circuit.num_nodes().min(size);
            Self::stamp_nodal_gmin(circuit, matrix, gmin_floor);
            // Stamp linear devices
            let currents = circuit.stamp_dc_bias(matrix, &mut rhs, 1.);
            // A device that cannot evaluate finitely at this iterate has
            // rejected the iterate, not the circuit: the operating point is
            // exactly where GMIN and source stepping exist to walk in from a
            // reachable one. Leave through the same door a failed linear solve
            // uses so the continuation ladder below still runs; a structural
            // stamping failure keeps ending the solve immediately.
            if let Err(error) = self.try_stamp_operating_point_newton_system(
                circuit,
                matrix,
                (&mut rhs, currents),
                OperatingPointProbe {
                    solution: &solution,
                    time: 0.0,
                    analysis: crate::xspice::AnalysisType::DcOp,
                    junction_gmin: self
                        .effective_device_junction_gmin(self.config.convergence_config.gmin_target),
                },
                false,
                &mut correction_rhs,
            ) {
                if error.nonfinite_trial_detail().is_none() {
                    return Err(error);
                }
                log::debug!("Rejecting a non-finite DC trial iterate: {error}");
                direct_solver_error = Some(error);
                break;
            }
            Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, gmin_floor)?;
            let solve_result = if uses_direct_correction {
                Self::solve_direct_dc_correction(
                    matrix,
                    &rhs,
                    solve_denominator_floors.as_deref(),
                    &solution,
                    &mut raw_solution,
                    DcSolve::NewtonIteration,
                )
            } else {
                Self::solve_dc_linearization_system(
                    matrix,
                    &rhs,
                    solve_denominator_floors.as_deref(),
                    &mut raw_solution,
                    DcSolve::NewtonIteration,
                )
            };
            match solve_result {
                Ok(()) => {}
                Err(err) => {
                    direct_solver_error = Some(err);
                    break;
                }
            }
            if refines_solve && !uses_direct_correction {
                self.refine_newton_solution(circuit, matrix, &rhs, &mut raw_solution);
            }
            if let Some(bound) = &thermal_step_bound {
                bound.impose(
                    matrix,
                    solve_denominator_floors.as_deref(),
                    &solution,
                    &mut raw_solution,
                );
            }
            // Voltage-limiting style damping is critical for strongly-coupled
            // semiconductor nonlinearities, but it can unnecessarily throttle
            // behavioral-only fixed-point updates (e.g., B-source macros that
            // legitimately require kilovolt-level solution jumps).
            let damps_steps = requires_conservative_nonlinear_limiting && !junction_owns_steps;
            let mut damped_solution;
            let mut blends_step = false;
            let new_solution = if damps_steps {
                damped_solution = self.apply_damping_strategy_for_circuit(
                    circuit.has_b3soi_devices(),
                    &circuit.non_electrical_state_mask(),
                    DampingStep {
                        old: &solution,
                        proposal: &raw_solution,
                        damping_state: &mut damping_state,
                    },
                    junction_owns_steps,
                    |trial| self.nonlinear_merit(circuit, matrix, trial),
                );
                blends_step = damped_solution != raw_solution;
                &mut damped_solution
            } else if line_searches_veriloga_steps {
                damped_solution =
                    self.line_search_veriloga_step(&solution, &raw_solution, |trial| {
                        self.nonlinear_merit(circuit, matrix, trial)
                    });
                blends_step = damped_solution != raw_solution;
                &mut damped_solution
            } else {
                &mut raw_solution
            };
            // A raw MNA solution already satisfies its ideal-source rows and
            // must remain untouched: re-projecting a controlled voltage after
            // the solve can sacrifice KCL at an adjacent stiff impedance.
            // Damping, in contrast, deliberately blends node values and must
            // restore the exact voltage constraints before the next iterate.
            if blends_step {
                circuit.enforce_dc_ideal_voltage_constraints(new_solution)?;
            }
            // Device limiting and the selected damping strategy govern finite
            // Newton updates; acceptance still requires the nonlinear residual.
            Self::reset_nonfinite_values(new_solution);
            // A linearisation can leave a node no DC conductance but gmin: a
            // CMOS gate whose pull-up sits at vgd = 0 on the saturation edge
            // while its pull-down is cut off solves for I/gmin there, and each
            // gate downstream multiplies that by gm/gmin. Where no element
            // has gain, such a node is outside every reachable operating point.
            if let Some(voltage_box) = &voltage_box {
                voltage_box.project(new_solution);
            }
            // Check convergence (both voltage change and device convergence)
            let voltage_converged =
                self.dc_newton_update_convergence_met(
                    &solution,
                    new_solution,
                    &startup_seed,
                    node_count,
                    iteration,
                ) && self.nature_update_converged(circuit, &solution, new_solution);
            let linearized_residual_converged = if uses_direct_correction {
                linearized_delta.clear();
                linearized_delta.extend(
                    new_solution
                        .iter()
                        .zip(&solution)
                        .map(|(next, old)| next - old),
                );
                self.residual_convergence_met(circuit, matrix, &linearized_delta, &rhs)
            } else {
                self.residual_convergence_met(circuit, matrix, new_solution, &rhs)
            };
            // Device convergence must be checked at the candidate iterate, not the prior iterate.
            self.update_device_states_for_dc(circuit, matrix.team(), new_solution);
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                let max_dv = solution
                    .iter()
                    .zip(new_solution.iter())
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0_f64, f64::max);
                let limited = circuit
                    .bjts
                    .devices
                    .iter()
                    .filter(|bjt| bjt.legacy_junction_limited_for_trace())
                    .count();
                let nl_res = self.nonlinear_merit(circuit, matrix, new_solution);
                log::debug!(
                    "DCTRACE iter={iteration} max_dv={max_dv:.3e} vconv={voltage_converged} dconv={device_converged} linres={linearized_residual_converged} limited_bjts={limited} merit={nl_res:?}"
                );
            }
            let nonlinear_residual_converged = voltage_converged
                && device_converged
                && self.try_nonlinear_residual_converged(circuit, matrix, new_solution)?;
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;
            // A correction within RELTOL does not mean that Newton has settled.
            // On an exponential it gains about a factor of e an iteration, and
            // the residual is refused until it is through. It has stalled once
            // its corrections stop shrinking or no longer matter.
            let correction = solution
                .iter()
                .zip(new_solution.iter())
                .take(node_count)
                .map(|(prior, next)| (next - prior).abs())
                .fold(0.0, Value::max);
            let approaches = correction > self.voltage_abstol() && correction < smallest_correction;
            smallest_correction = smallest_correction.min(correction);
            let repeats_prior_iterate = track_limit_cycles
                && !voltage_converged
                && recent_iterates
                    .iter()
                    .rev()
                    .skip(Self::DC_LIMIT_CYCLE_MIN_PERIOD - 1)
                    .any(|prior| {
                        self.node_voltage_convergence_met(prior, new_solution, node_count)
                    });
            std::mem::swap(&mut solution, new_solution);
            if voltage_converged && device_converged && nonlinear_residual_converged {
                if self.config.resolved_numerical_policy().nonlinear != NonlinearPolicy::Xyce
                    && let Some(refined) =
                        self.refine_fallback_candidate(circuit, matrix, &solution, abort)?
                {
                    return Ok(refined);
                }
                return Ok(solution);
            }

            if repeats_prior_iterate {
                limit_cycle_hits += 1;
                if limit_cycle_hits >= Self::DC_LIMIT_CYCLE_HIT_LIMIT {
                    limit_cycle_detected = true;
                    break;
                }
            } else {
                limit_cycle_hits = 0;
            }
            if track_limit_cycles {
                if recent_iterates.len() == Self::DC_LIMIT_CYCLE_HISTORY {
                    recent_iterates.pop_front();
                }
                recent_iterates.push_back(solution.clone());
            }

            if voltage_converged && device_converged && !nonlinear_residual_converged && !approaches
            {
                residual_stall_iterations += 1;
                if residual_stall_iterations >= Self::DC_RESIDUAL_STALL_LIMIT {
                    residual_stalled = true;
                    *stalled = true;
                    break;
                }
            } else {
                residual_stall_iterations = 0;
            }
        }
        // A system singular without the nodal floor goes no further: its
        // caller solves again at the floor (`solve_at_zero_dc_nodal_floor`).
        // A Newton that only failed to converge goes on to the aids, which
        // end at the same zero floor, as ngspice's GMIN stepping does.
        if circuit.zero_dc_nodal_floor
            && matches!(
                direct_solver_error,
                Some(SimulationError::Solver(SolverError::SingularMatrix))
            )
        {
            return Err(direct_solver_error.unwrap_or(SimulationError::ConvergenceFailed(0)));
        }
        // Name the KCL equations the abort iterate left worst-violated, while
        // the linearization that produced it is still stamped. Reaching here
        // means the direct Newton gave up — a converged solve returned from
        // inside the loop — so a passing run never pays for this. A rescued
        // run pays one residual pass and then discards it, because the
        // attribution is only recorded where the failure is actually
        // returned.
        let newton_failure = if uses_direct_correction {
            // The last Newton RHS describes increments at the preceding
            // iterate. Re-evaluate physical currents at the abort iterate
            // before attributing a failed KCL equation.
            let snapshot = circuit.nonlinear_state_snapshot();
            let failure = matrix.with_probe_values(|probe, rhs| {
                Self::stamp_nodal_gmin(circuit, probe, gmin_floor);
                let currents = circuit.stamp_dc_bias(probe, rhs, 1.);
                if self
                    .try_stamp_operating_point_newton_system(
                        circuit,
                        probe,
                        (rhs, currents),
                        OperatingPointProbe {
                            solution: &solution,
                            time: 0.0,
                            analysis: crate::xspice::AnalysisType::DcOp,
                            junction_gmin: self.effective_device_junction_gmin(
                                self.config.convergence_config.gmin_target,
                            ),
                        },
                        true,
                        &mut correction_rhs,
                    )
                    .is_err()
                {
                    return (Vec::new(), 0);
                }
                self.newton_failure_sites(circuit, probe, &solution, rhs, true)
            });
            circuit.restore_nonlinear_state(snapshot);
            failure
        } else {
            self.newton_failure_sites(circuit, matrix, &solution, &rhs, false)
        };

        // Log diagnostic information when falling back to convergence aids.
        // A direct solve the aids then rescue is progress, not a warning: the
        // operating point is reported converged, and when every aid fails
        // the error returned carries the failure.
        if let Some(detail) = direct_solver_error
            .as_ref()
            .and_then(SimulationError::nonfinite_trial_detail)
        {
            log::info!(
                "DC Newton-Raphson rejected a non-finite device trial iterate after {} iteration(s): {}. Trying configured convergence aids...",
                direct_iterations.max(1),
                detail
            );
        } else if let Some(err) = direct_solver_error.as_ref() {
            log::info!(
                "DC Newton-Raphson linear solve failed after {} iteration(s): {}. Trying configured convergence aids...",
                direct_iterations.max(1),
                err
            );
        } else if limit_cycle_detected {
            log::info!(
                "DC Newton-Raphson entered a repeated-iterate limit cycle after {} iterations. Trying configured convergence aids...",
                direct_iterations.max(1)
            );
        } else if residual_stalled {
            log::info!(
                "DC Newton-Raphson residual checks stalled after {} iterations. Trying configured convergence aids...",
                direct_iterations.max(1)
            );
        } else {
            log::info!(
                "DC Newton-Raphson did not converge after {} iterations. Trying configured convergence aids...",
                dc_max_iterations
            );
        }

        if residual_stalled
            && !circuit.has_b3soi_devices()
            && let Some(refined) =
                self.refine_fallback_candidate(circuit, matrix, &solution, abort)?
        {
            log::info!(
                "Residual-stalled DC Newton candidate accepted after static-device polishing."
            );
            return Ok(refined);
        }

        // Every aid below deforms the same equations the direct Newton could
        // not evaluate finitely, so each one fails for that same reason and
        // reports it as an iteration count. Keep the diagnostic that names the
        // instance, the operator and the voltages, and hand it back whichever
        // aid runs out first.
        let nonfinite_direct_failure = direct_solver_error
            .as_ref()
            .and_then(SimulationError::nonfinite_trial)
            .cloned();

        let conv_cfg = &self.config.convergence_config;
        let allow_source = conv_cfg.source_stepping;
        let allow_pseudo = conv_cfg.pseudo_transient;
        let allow_gmin = conv_cfg.gmin_stepping;
        let allow_arc = conv_cfg.arc_length;
        if !allow_source && !allow_pseudo && !allow_gmin && !allow_arc {
            if let Some(err) = direct_solver_error {
                return Err(err);
            }
            return Err(self.newton_non_convergence_error(newton_failure, dc_max_iterations));
        }

        // A finite linear presolve can be far from the nonlinear basin (for
        // example a current-driven, initially cut-off MOS channel). If its
        // damped Newton path stalls, retry from the device startup seeds before
        // deforming the equations. No voltage magnitude decides seed validity.
        if residual_stalled {
            let restart_state = circuit.nonlinear_state_snapshot();
            let mut restart_seed = vec![0.0; size];
            Self::apply_bjt_initial_guess_correction(&mut restart_seed, circuit, true);
            Self::apply_b3soi_pd_initial_guess_correction(&mut restart_seed, circuit);
            Self::apply_bsim4_internal_gate_initial_guess_correction(&mut restart_seed, circuit);
            Self::apply_vbic_internal_initial_guess_correction(&mut restart_seed, circuit);
            if restart_seed != startup_seed {
                self.prime_operating_point_seed(
                    circuit,
                    &restart_seed,
                    0.0,
                    crate::xspice::AnalysisType::DcOp,
                );
                if let Some(restarted) =
                    self.warm_restart_after_fallback(circuit, matrix, &restart_seed, abort)?
                {
                    log::info!("Residual-stalled DC Newton converged from device startup seeds.");
                    return Ok(restarted);
                }
            }
            circuit.restore_nonlinear_state(restart_state);
        }

        if limit_cycle_detected && !circuit.bjts.is_empty() {
            let hints = Self::legacy_bjt_half_bias_startup_hints(circuit, &startup_seed)
                .into_iter()
                .map(|(positive, voltage)| StartupVoltageConstraint {
                    positive,
                    negative: 0,
                    voltage,
                })
                .collect::<Vec<_>>();
            if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                log::debug!(
                    "DCTRACE legacy_bjt_half_bias hints={hints:?} startup={:?}",
                    startup_seed
                        .iter()
                        .take(circuit.num_nodes())
                        .collect::<Vec<_>>()
                );
            }
            if !hints.is_empty() {
                let startup_state = circuit.nonlinear_state_snapshot();
                circuit.reset_legacy_bjt_operating_point_history();
                match self.solve_nonlinear_dc_startup_with_constraints_and_abort(
                    circuit,
                    matrix,
                    &startup_seed,
                    &hints,
                    abort,
                ) {
                    Ok(constrained_seed) => {
                        if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                            log::debug!(
                                "DCTRACE legacy_bjt_half_bias constrained={:?}",
                                constrained_seed
                                    .iter()
                                    .take(circuit.num_nodes())
                                    .collect::<Vec<_>>()
                            );
                        }
                        match self.warm_restart_after_fallback(
                            circuit,
                            matrix,
                            &constrained_seed,
                            abort,
                        ) {
                            Ok(Some(restarted)) => {
                                log::info!(
                                    "Legacy BJT half-bias startup escaped a rail-limited DC cycle."
                                );
                                return Ok(restarted);
                            }
                            Ok(None) => {
                                if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                                    log::debug!(
                                        "DCTRACE legacy_bjt_half_bias unconstrained restart rejected"
                                    );
                                }
                            }
                            Err(SimulationError::Aborted) => {
                                return Err(SimulationError::Aborted);
                            }
                            Err(error) => {
                                if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                                    log::debug!(
                                        "DCTRACE legacy_bjt_half_bias restart_error={error}"
                                    );
                                }
                                log::debug!("Legacy BJT half-bias restart failed: {error}");
                            }
                        }
                    }
                    Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                    Err(error) => {
                        if std::env::var("RSPICE_DC_TRACE").as_deref() == Ok("1") {
                            log::debug!("DCTRACE legacy_bjt_half_bias constrained_error={error}");
                        }
                        log::debug!("Legacy BJT half-bias constrained startup failed: {error}");
                    }
                }
                circuit.restore_nonlinear_state(startup_state);
            }
        }

        if let Some(legacy_seed) = self.legacy_hfet_inverse_branch_seed(circuit, &startup_seed) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some(restarted) =
                self.warm_restart_after_fallback(circuit, matrix, &legacy_seed, abort)?
            {
                log::info!(
                    "Legacy HFET inverse-branch restart accepted after direct Newton failed."
                );
                return Ok(restarted);
            }
        }

        let zero_seed = vec![0.0; solution.len()];
        // A B3SOI direct Newton that fails against the floating-body DC floor
        // (SmartVbs holds the evaluated Vbs at 0 while the node keeps moving)
        // leaves the body node wherever the limited steps carried it, which
        // can be hundreds of volts below the source; no aid's step limit walks
        // it back. ngspice starts each operating-point aid afresh, zeroing the
        // node vector and the device state (cktop.c: dynamic_gmin, new_gmin,
        // gillespie_src), so the aids here restart from the direct Newton's
        // own seed; every aid also reopens the devices on their MODEINITJCT
        // load.
        let mut fallback_seed = if circuit.has_b3soi_devices() {
            Self::sanitize_initial_guess(&startup_seed, solution.len())
        } else {
            self.prefer_lower_merit_scaled_seed(circuit, matrix, &solution, &zero_seed, 1.0)
        };
        let gate_generation_aid = circuit.has_jfet_gate_generation_branches();

        // The aids run in ngspice's order (cktop.c, CKTop): dynamic GMIN
        // stepping, true GMIN stepping when it fails, then source stepping,
        // then the continuation methods. The Xyce policy has no true GMIN
        // stage: Xyce's GMIN continuation is the nodal homotopy alone.
        if allow_gmin {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let gmin_state = circuit.nonlinear_state_snapshot();
            let walked = match self.gmin_stepping_nonlinear_with_abort(
                circuit,
                matrix,
                &fallback_seed,
                abort,
            ) {
                Err(dynamic)
                    if self.config.resolved_numerical_policy().nonlinear
                        != NonlinearPolicy::Xyce
                        && !abort.is_aborted() =>
                {
                    circuit.restore_nonlinear_state(gmin_state.clone());
                    log::info!(
                        "Dynamic GMIN stepping failed with {dynamic}. Trying true GMIN stepping."
                    );
                    self.true_gmin_stepping_nonlinear_with_abort(
                        circuit,
                        matrix,
                        &fallback_seed,
                        abort,
                    )
                    .map_err(|true_failure| {
                        log::info!("True GMIN stepping failed with {true_failure}.");
                        dynamic
                    })
                }
                walked => walked,
            };
            match walked {
                Ok(gmin_solution) => {
                    if let Some(candidate) = self.evaluate_fallback_candidate(
                        circuit,
                        matrix,
                        gmin_solution.clone(),
                        "GMIN stepping",
                        abort,
                    )? {
                        return Ok(candidate);
                    }
                    fallback_seed = self.prefer_lower_merit_scaled_seed(
                        circuit,
                        matrix,
                        &fallback_seed,
                        &gmin_solution,
                        1.0,
                    );
                    if let Some(restarted) =
                        self.warm_restart_after_fallback(circuit, matrix, &fallback_seed, abort)?
                    {
                        log::info!(
                            "GMIN stepping warmed the nonlinear state; direct Newton restart accepted."
                        );
                        return Ok(restarted);
                    }
                }
                Err(e) => {
                    circuit.restore_nonlinear_state(gmin_state);
                    if !allow_source && !allow_pseudo && !allow_arc && !gate_generation_aid {
                        return Err(prefer_nonfinite_trial_failure(e, &nonfinite_direct_failure));
                    }
                    log::info!(
                        "GMIN stepping failed with {}. Escalating to next configured aid.",
                        e
                    );
                }
            }
        }

        if circuit.has_b3soi_self_heating() && allow_source {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let thermal_state = circuit.nonlinear_state_snapshot();
            circuit.set_b3soi_self_heating_startup_disabled(true);
            let mut electrical_seed = fallback_seed.clone();
            circuit.zero_b3soi_self_heating_temperature_guess(&mut electrical_seed);
            let node_count = circuit.num_nodes().min(electrical_seed.len());
            electrical_seed[node_count..].fill(0.0);
            let mut electrical_result = self.source_stepping_nonlinear_with_guess_and_abort(
                circuit,
                matrix,
                &electrical_seed,
                abort,
            );
            if electrical_result.is_err() && !abort.is_aborted() {
                circuit.reset_b3soi_operating_point_history();
                if let Some(direct_electrical_solution) =
                    self.warm_restart_after_fallback(circuit, matrix, &electrical_seed, abort)?
                {
                    electrical_result = Ok(direct_electrical_solution);
                }
            }
            circuit.restore_nonlinear_state(thermal_state);
            match electrical_result {
                Ok(electrical_solution) => {
                    let mut coupled_seed = electrical_solution;
                    circuit.seed_b3soi_self_heating_temperature_guess(&mut coupled_seed);
                    circuit.prime_b3soi_operating_point_from_solution(&coupled_seed);
                    if let Some(restarted) =
                        self.warm_restart_after_fallback(circuit, matrix, &coupled_seed, abort)?
                    {
                        log::info!(
                            "B3SOI electrothermal startup warmed the nonlinear state; direct Newton restart accepted."
                        );
                        return Ok(restarted);
                    }
                    if let Some(restarted) = self.static_probe_restart_after_fallback(
                        circuit,
                        matrix,
                        &coupled_seed,
                        abort,
                    )? {
                        log::info!(
                            "B3SOI electrothermal startup required static-probe polishing and is now accepted."
                        );
                        return Ok(restarted);
                    }
                    fallback_seed = self.prefer_lower_merit_scaled_seed(
                        circuit,
                        matrix,
                        &fallback_seed,
                        &coupled_seed,
                        1.0,
                    );
                }
                Err(e) => {
                    if abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    log::info!(
                        "B3SOI electrothermal startup failed with {}. Continuing with configured aids.",
                        e
                    );
                }
            }
        }

        if allow_source {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let source_state = circuit.nonlinear_state_snapshot();
            match self.source_stepping_nonlinear_with_guess_and_abort(
                circuit,
                matrix,
                &fallback_seed,
                abort,
            ) {
                Ok(source_stepped) => {
                    log::debug!(
                        "DC operating point after source stepping ({} nodes): {:?}",
                        source_stepped.len(),
                        source_stepped.iter().take(10).collect::<Vec<_>>()
                    );
                    if let Some(candidate) = self.evaluate_fallback_candidate(
                        circuit,
                        matrix,
                        source_stepped.clone(),
                        "Source stepping",
                        abort,
                    )? {
                        return Ok(candidate);
                    }
                    fallback_seed = self.prefer_lower_merit_scaled_seed(
                        circuit,
                        matrix,
                        &fallback_seed,
                        &source_stepped,
                        1.0,
                    );
                    if let Some(restarted) =
                        self.warm_restart_after_fallback(circuit, matrix, &fallback_seed, abort)?
                    {
                        log::info!(
                            "Source stepping warmed the nonlinear state; direct Newton restart accepted."
                        );
                        return Ok(restarted);
                    }
                }
                Err(e) => {
                    circuit.restore_nonlinear_state(source_state);
                    if !allow_pseudo && !allow_arc && !gate_generation_aid {
                        return Err(prefer_nonfinite_trial_failure(e, &nonfinite_direct_failure));
                    }
                    log::info!(
                        "Source stepping failed with {}. Escalating to next configured aid.",
                        e
                    );
                }
            }
        }

        if allow_pseudo {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            match self.pseudo_transient_nonlinear_with_guess_and_abort(
                circuit,
                matrix,
                &fallback_seed,
                abort,
            ) {
                Ok(pseudo_solution) => {
                    log::debug!(
                        "DC operating point after pseudo-transient continuation ({} nodes): {:?}",
                        pseudo_solution.len(),
                        pseudo_solution.iter().take(10).collect::<Vec<_>>()
                    );
                    if let Some(candidate) = self.evaluate_fallback_candidate(
                        circuit,
                        matrix,
                        pseudo_solution.clone(),
                        "Pseudo-transient continuation",
                        abort,
                    )? {
                        return Ok(candidate);
                    }
                    fallback_seed = self.prefer_lower_merit_scaled_seed(
                        circuit,
                        matrix,
                        &fallback_seed,
                        &pseudo_solution,
                        1.0,
                    );
                    if let Some(restarted) =
                        self.warm_restart_after_fallback(circuit, matrix, &fallback_seed, abort)?
                    {
                        log::info!(
                            "Pseudo-transient continuation warmed the nonlinear state; direct Newton restart accepted."
                        );
                        return Ok(restarted);
                    }
                }
                Err(e) => {
                    if !allow_arc && !gate_generation_aid {
                        return Err(prefer_nonfinite_trial_failure(e, &nonfinite_direct_failure));
                    }
                    log::info!(
                        "Pseudo-transient continuation failed with {}. Escalating to next configured aid.",
                        e
                    );
                }
            }
        }

        if gate_generation_aid {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            match self.gate_generation_stepping_nonlinear_with_abort(
                circuit,
                matrix,
                &fallback_seed,
                abort,
            ) {
                Ok(gate_solution) => {
                    log::info!(
                        "Gate generation continuation produced a DC operating-point candidate."
                    );
                    if let Some(candidate) = self.evaluate_fallback_candidate(
                        circuit,
                        matrix,
                        gate_solution.clone(),
                        "Gate generation continuation",
                        abort,
                    )? {
                        return Ok(candidate);
                    }
                    fallback_seed = self.prefer_lower_merit_scaled_seed(
                        circuit,
                        matrix,
                        &fallback_seed,
                        &gate_solution,
                        1.0,
                    );
                    if let Some(restarted) =
                        self.warm_restart_after_fallback(circuit, matrix, &fallback_seed, abort)?
                    {
                        log::info!(
                            "Gate generation continuation warmed the nonlinear state; direct Newton restart accepted."
                        );
                        return Ok(restarted);
                    }
                }
                Err(e) => {
                    if !allow_arc {
                        return Err(prefer_nonfinite_trial_failure(e, &nonfinite_direct_failure));
                    }
                    log::info!(
                        "Gate generation continuation failed with {}. Escalating to arc-length continuation.",
                        e
                    );
                }
            }
        }

        if allow_arc {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let arc_solution = self.arc_length_continuation_nonlinear_with_guess_and_abort(
                circuit,
                matrix,
                &fallback_seed,
                abort,
            )?;
            if let Some(candidate) = self.evaluate_fallback_candidate(
                circuit,
                matrix,
                arc_solution.clone(),
                "Arc-length continuation",
                abort,
            )? {
                return Ok(candidate);
            }
            if let Some(restarted) =
                self.warm_restart_after_fallback(circuit, matrix, &arc_solution, abort)?
            {
                log::info!(
                    "Arc-length continuation warmed the nonlinear state; direct Newton restart accepted."
                );
                return Ok(restarted);
            }
        }
        Err(prefer_nonfinite_trial_failure(
            self.newton_non_convergence_error(newton_failure, dc_max_iterations),
            &nonfinite_direct_failure,
        ))
    }

    pub(crate) fn solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        initial_guess: &[Value],
        node_hints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let (solution, _) = self.solve_transient_op_held_stage(
            circuit,
            matrix,
            time,
            initial_guess,
            node_hints,
            ConstrainedStage {
                nodal_gmin: None,
                max_iterations: self.continuation_iteration_budget(1, 64),
            },
            abort,
        )?;
        Ok(solution)
    }

    /// One held transient operating-point solve: Newton with each of
    /// `node_hints` pinned, at the nodal conductance `stage.nodal_gmin` (the
    /// floor when `None`). Returns the solution and the iterations it took.
    #[allow(clippy::too_many_arguments)]
    fn solve_transient_op_held_stage(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        initial_guess: &[Value],
        node_hints: &[StartupVoltageConstraint],
        stage: ConstrainedStage,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, usize), SimulationError> {
        let size = circuit.matrix_size();
        let node_count = circuit.num_nodes().min(size);
        let floor = self.transient_operating_point_nodal_gmin_floor(circuit);
        let gmin_floor = stage.nodal_gmin.unwrap_or(floor);
        let junction_gmin = self.effective_device_junction_gmin(floor);
        let mut solution = Self::sanitize_initial_guess(initial_guess, size);
        Self::seed_node_voltage_hints(circuit, &mut solution, node_hints);
        self.prime_operating_point_seed(
            circuit,
            &solution,
            time,
            crate::xspice::AnalysisType::Transient,
        );

        let mut rhs = vec![0.0; size];
        let mut new_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        // The Xyce DC update test includes branch currents and cannot accept
        // the first Newton correction. Adding a large correction to the seed
        // can otherwise leave cancellation error in a tiny source current.
        let startup_seed = solution.clone();
        let max_iterations = stage.max_iterations;
        let mut refines_solve = false;
        // The held Newton bounds its step under device junction limiting, and
        // for a Verilog-A model that limits nothing itself
        // (`has_veriloga_instance_without_limiting`), whose raw step nothing
        // else keeps inside its domain: unbounded, the generated EKV 2.6
        // ring's first held step left it.
        let mut held_step_bound = (!node_hints.is_empty()
            && (Self::junction_limiting_owns_newton_steps(circuit)
                || circuit.has_veriloga_instance_without_limiting()))
        .then(|| damping::HeldStepBound::of(circuit));
        // The last iterate every model evaluated, which a rejected trial
        // halves back toward.
        let mut last_evaluated: Option<Vec<Value>> = None;

        for iteration in 0..max_iterations {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            matrix.clear_values();
            rhs.fill(0.0);
            circuit.refresh_jiles_atherton_inductances(&solution);
            let currents = Self::stamp_transient_operating_point_linear(
                circuit, matrix, &mut rhs, time, gmin_floor, false,
            );
            if let Err(error) = self.try_stamp_operating_point_newton_system(
                circuit,
                matrix,
                (&mut rhs, currents),
                OperatingPointProbe {
                    solution: &solution,
                    time,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
                false,
                &mut correction_rhs,
            ) {
                // A model that is not finite at a trial iterate rejects that
                // step, not the startup: halve it back toward the last iterate
                // every model evaluated, as the quasi-periodic Newton does, at
                // the cost of an iteration of the stage's budget. The seed has
                // no iterate behind it, so a refusal there is reported.
                let Some(last) = last_evaluated
                    .as_ref()
                    .filter(|_| error.nonfinite_trial().is_some())
                else {
                    return Err(error);
                };
                log::debug!("Halving a held startup step back from a non-finite trial: {error}");
                for (value, previous) in solution.iter_mut().zip(last) {
                    *value = 0.5 * (*value + *previous);
                }
                continue;
            }
            last_evaluated
                .get_or_insert_with(Vec::new)
                .clone_from(&solution);
            if gmin_floor <= floor {
                Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, gmin_floor)?;
            }
            Self::apply_node_voltage_constraints_at(
                circuit,
                matrix,
                &mut rhs,
                node_hints,
                &solution,
                uses_direct_correction,
            )?;

            if uses_direct_correction {
                Self::solve_direct_dc_correction(
                    matrix,
                    &rhs,
                    None,
                    &solution,
                    &mut new_solution,
                    DcSolve::NewtonIteration,
                )?;
            } else {
                Self::solve_dc_newton_iteration(matrix, &rhs, &mut new_solution)
                    .map_err(SimulationError::Solver)?;
                if refines_solve {
                    self.refine_newton_solution(circuit, matrix, &rhs, &mut new_solution);
                }
            }
            if let Some(bound) = &mut held_step_bound {
                bound.impose(&solution, &mut new_solution);
                circuit.enforce_ideal_voltage_constraints(&mut new_solution, time)?;
            }
            Self::reset_nonfinite_values(&mut new_solution);
            Self::enforce_node_voltage_hints(circuit, matrix, &mut new_solution, node_hints);

            let voltage_converged =
                self.dc_newton_update_convergence_met(
                    &solution,
                    &new_solution,
                    &startup_seed,
                    node_count,
                    iteration,
                ) && self.nature_update_converged(circuit, &solution, &new_solution);
            self.update_device_states_for_operating_point(
                circuit,
                matrix.team(),
                OperatingPointProbe {
                    solution: &new_solution,
                    time,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
            );
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            let nonlinear_residual_converged = voltage_converged
                && device_converged
                && self.constrained_transient_op_residual_converged(
                    circuit,
                    matrix,
                    &new_solution,
                    time,
                    node_hints,
                    TransientOpConductances {
                        nodal_gmin: gmin_floor,
                        junction_gmin,
                        use_transient_current_seed: false,
                    },
                )?;
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;

            std::mem::swap(&mut solution, &mut new_solution);
            if voltage_converged && device_converged && nonlinear_residual_converged {
                // A stage above the floor holds the private nodes with its
                // own conductance; only the circuit's own system settles them.
                if gmin_floor <= floor {
                    self.check_settled_compact_model_private_nodes(circuit, &solution)?;
                }
                return Ok((solution, iteration + 1));
            }
        }

        Err(SimulationError::ConvergenceFailed(max_iterations))
    }

    pub(in crate::engine) fn solve_linear_transient_operating_point_with_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        self.solve_linear_transient_operating_point_with_constraints_and_abort(
            circuit,
            matrix,
            time,
            &[],
            abort,
        )
    }

    pub(in crate::engine) fn solve_linear_transient_operating_point_with_constraints_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        self.solve_without_the_nodal_floor_first(circuit, matrix, abort, |circuit, matrix| {
            self.solve_linear_transient_operating_point_at_current_floor(
                circuit,
                matrix,
                time,
                node_constraints,
                abort,
            )
        })
    }

    fn solve_linear_transient_operating_point_at_current_floor(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        let nodal_gmin = if self.config.resolved_numerical_policy().nonlinear
            == NonlinearPolicy::Xyce
            && !node_constraints.is_empty()
        {
            0.0
        } else {
            self.transient_operating_point_nodal_gmin_floor(circuit)
        };
        let primary = self.solve_linear_transient_constraint_system(
            circuit,
            matrix,
            LinearTransientConstraintSolve {
                time,
                nodal_gmin,
                linear_system: TransientOperatingPointLinearSystem::IdealInductorShorts,
                constraints: node_constraints,
            },
            abort,
        );
        match primary {
            Ok(values) => Ok(TransientOperatingPointSolution {
                values,
                accepted_contract: node_constraints.is_empty().then_some(
                    AcceptedTransientOperatingPointContract {
                        linear_system: TransientOperatingPointLinearSystem::IdealInductorShorts,
                        nodal_gmin,
                        junction_gmin: None,
                    },
                ),
            }),
            Err(_) if !circuit.inductors.is_empty() => {
                match self.solve_linear_transient_constraint_system(
                    circuit,
                    matrix,
                    LinearTransientConstraintSolve {
                        time,
                        nodal_gmin,
                        linear_system: TransientOperatingPointLinearSystem::CurrentSeededInductors,
                        constraints: node_constraints,
                    },
                    abort,
                ) {
                    Ok(values) => Ok(TransientOperatingPointSolution {
                        values,
                        accepted_contract: node_constraints.is_empty().then_some(
                            AcceptedTransientOperatingPointContract {
                                linear_system:
                                    TransientOperatingPointLinearSystem::CurrentSeededInductors,
                                nodal_gmin,
                                junction_gmin: None,
                            },
                        ),
                    }),
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn solve_linear_transient_constraint_system(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solve: LinearTransientConstraintSolve<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let LinearTransientConstraintSolve {
            time,
            nodal_gmin,
            linear_system,
            constraints,
        } = solve;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        matrix.clear_values();
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let roundoff = Self::stamp_linear_transient_operating_point_system(
            circuit,
            matrix,
            &mut rhs,
            time,
            nodal_gmin,
            linear_system,
        )?;
        // A direct clamp writes the difference into the matrix itself.
        // Each floating group retains a physical KCL row, so its common
        // mode and rank are determined in the same sparse solve. Only a
        // Newton correction depends on a reference solution.
        Self::apply_node_voltage_constraints(circuit, matrix, &mut rhs, constraints)?;
        let mut values = if constraints.is_empty() {
            Self::solve_linear_bias(circuit, matrix, &rhs, roundoff)
        } else {
            matrix.solve(&rhs)
        }
        .map_err(SimulationError::Solver)?;
        if !values.iter().all(|value| value.is_finite()) {
            return Err(SimulationError::Solver(
                crate::solver::SolverError::SingularMatrix,
            ));
        }
        Self::enforce_node_voltage_hints(circuit, matrix, &mut values, constraints);
        for constraint in constraints {
            let (clamped, _, _) =
                Self::startup_constraint_clamp_orientation(circuit, matrix, constraint);
            if !Self::node_voltage_constraint_pins_node(circuit, matrix, clamped) {
                // Preserve SPICE's established source-conflict contract: a
                // node row carrying an ideal branch current outvotes a
                // startup clamp rather than pretending both ideal equations
                // were satisfied.
                continue;
            }
            let positive = values.get(constraint.positive.wrapping_sub(1)).copied();
            let negative = if constraint.negative == 0 {
                Some(0.0)
            } else {
                values.get(constraint.negative - 1).copied()
            };
            let Some((positive, negative)) = positive.zip(negative) else {
                continue;
            };
            let residual = positive - negative - constraint.voltage;
            let tolerance = 256.0
                * Value::EPSILON
                * positive
                    .abs()
                    .max(negative.abs())
                    .max(constraint.voltage.abs())
                    .max(1.0);
            if residual.abs() > tolerance {
                return Err(SimulationError::Circuit(format!(
                    "differential startup constraint solve residual {residual:.17e} exceeds {tolerance:.17e}"
                )));
            }
        }
        Ok(values)
    }

    pub(in crate::engine) fn solve_nonlinear_transient_op_with_node_hints_and_abort(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        hints: &StartupVoltageHints,
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        let solution =
            self.solve_without_the_nodal_floor_first(circuit, matrix, abort, |circuit, matrix| {
                self.solve_nonlinear_transient_op_with_node_hints_unchecked(
                    circuit,
                    matrix,
                    time,
                    hints,
                    node_constraints,
                    abort,
                )
            })?;
        self.check_settled_compact_model_private_nodes(circuit, &solution.values)?;
        Ok(solution)
    }

    /// The operating point a transient starts from, solved again from `guess`,
    /// a solution for slightly different device values.
    pub(in crate::engine) fn solve_transient_op_from_solution(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        guess: &[Value],
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        let solution =
            self.solve_without_the_nodal_floor_first(circuit, matrix, abort, |circuit, matrix| {
                self.solve_nonlinear_transient_op_from_start(
                    circuit,
                    matrix,
                    TransientOpStart {
                        time: 0.0,
                        guess: guess.to_vec(),
                        current_seeded_inductors: false,
                        projection: NoGainProjection::Projected,
                    },
                    &StartupVoltageHints::default(),
                    node_constraints,
                    abort,
                )
            })?;
        self.check_settled_compact_model_private_nodes(circuit, &solution.values)?;
        Ok(solution)
    }

    fn solve_nonlinear_transient_op_with_node_hints_unchecked(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        time: Value,
        hints: &StartupVoltageHints,
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        // A linear presolve sees every off-channel load as disconnected, so
        // static CMOS starts from the levels its supplies drive through the
        // conducting channels instead. Levels that rest on an assumption wait
        // until the linear start has failed; a requested initial state is
        // never replaced.
        let mut rails = (self.config.resolved_numerical_policy().nonlinear
            != NonlinearPolicy::Xyce
            && !circuit.dc_nodal_floor_retained
            && !hints.has_nodesets
            && hints.constraints.is_empty()
            && node_constraints.is_empty())
        .then(|| {
            Self::bsim4_rail_guess(circuit, |source| {
                circuit.voltage_sources.transient_value_at(source, time)
            })
        })
        .flatten();
        let from_rails = |circuit: &mut CircuitData, matrix: &mut StaticMatrix, guess| {
            let state = circuit.nonlinear_state_snapshot();
            circuit.reopen_operating_point();
            let start = TransientOpStart {
                time,
                guess,
                current_seeded_inductors: false,
                projection: NoGainProjection::Projected,
            };
            match self.solve_nonlinear_transient_op_from_start(
                circuit,
                matrix,
                start,
                hints,
                node_constraints,
                abort,
            ) {
                Err(error)
                    if Self::is_recoverable_startup_error(&error)
                        || error.nonfinite_trial().is_some() =>
                {
                    circuit.restore_nonlinear_state(state);
                    Ok(None)
                }
                outcome => outcome.map(Some),
            }
        };
        if let Some(rails) = rails.take_if(|rails| rails.driven)
            && let Some(solution) = from_rails(circuit, matrix, rails.voltages)?
        {
            return Ok(solution);
        }

        let size = circuit.matrix_size();
        let mut current_seeded_inductors = false;
        let mut linear_guess = match self.linear_presolve_for_guess_with_linear_stamp(
            circuit,
            matrix,
            |circuit, matrix, rhs| {
                Self::stamp_transient_operating_point_linear(circuit, matrix, rhs, time, 0.0, false)
            },
        ) {
            Some(solution) => solution,
            None if circuit.has_xyce_core_inductors() => {
                // A zero-valued transient source in parallel with a Core
                // winding leaves its initial current underdetermined.
                // The ordinary DC-short matrix is singular. Reuse the
                // simulator's canonical current-seeded transient startup
                // equations for the nonlinear operating-point walk so the
                // seed remains deterministic without weakening ordinary DC
                // topology validation.
                let seeded = self.linear_presolve_for_guess_with_linear_stamp(
                    circuit,
                    matrix,
                    |circuit, matrix, rhs| {
                        Self::stamp_transient_current_seed_linear(
                            circuit, matrix, rhs, time, 0.0, true,
                        )
                    },
                );
                if seeded.is_some() {
                    current_seeded_inductors = true;
                }
                seeded.unwrap_or_else(|| vec![0.0; size])
            }
            None => vec![0.0; size],
        };
        Self::apply_vdmos_internal_initial_guess_correction(&mut linear_guess, circuit);
        // Xyce's transient operating point starts its Newton solve from the
        // zero solution with the `.IC` values written in (N_ANP_Transient.C:
        // 917-931, N_IO_InitialConditions.C:249-253), as its DC operating
        // point does (see `solve_nonlinear_with_node_hints_and_abort`). The
        // linear seed can instead put a junction deep in forward bias, such
        // as a transistor's base at its drive rail over a collector at
        // ground: Newton walks that junction down by about one emission
        // voltage per iteration, and its exponential conductance leaves the
        // matrix singular before the walk arrives. A failed zero start
        // retries from the linear seed.
        if self.config.resolved_numerical_policy().nonlinear == NonlinearPolicy::Xyce {
            let entry_state = circuit.nonlinear_state_snapshot();
            let zero_start = TransientOpStart {
                time,
                guess: vec![0.0; size],
                current_seeded_inductors,
                projection: NoGainProjection::Unprojected,
            };
            match self.solve_nonlinear_transient_op_from_start(
                circuit,
                matrix,
                zero_start,
                hints,
                node_constraints,
                abort,
            ) {
                Err(error) if Self::is_recoverable_startup_error(&error) && !abort.is_aborted() => {
                    circuit.restore_nonlinear_state(entry_state);
                    log::debug!(
                        "Xyce-compatible zero-start transient operating point failed ({error}); retrying from the linear startup seed."
                    );
                }
                outcome => return outcome,
            }
        }
        let direct = self.solve_nonlinear_transient_op_from_start(
            circuit,
            matrix,
            TransientOpStart {
                time,
                guess: linear_guess,
                current_seeded_inductors,
                projection: NoGainProjection::Projected,
            },
            hints,
            node_constraints,
            abort,
        );
        if matches!(direct, Err(SimulationError::ConvergenceFailed(_)))
            && !abort.is_aborted()
            && let Some(rails) = rails
            && let Some(solution) = from_rails(circuit, matrix, rails.voltages)?
        {
            return Ok(solution);
        }
        direct
    }

    /// A starting vector for single-supply static CMOS. Propagate a high
    /// rail through a PMOS with a low gate and a low rail through an NMOS
    /// with a high gate. Interconnect and body resistors have zero drop in
    /// this guess alone. Each node wakes its incident edges at most once.
    /// Leave a stack's isolated diffusion at midrail, but decline a floating
    /// gate, conflicting drives or a body not tied to its own rail.
    /// `source_value` gives the value of each independent voltage source.
    fn bsim4_rail_guess(
        circuit: &CircuitData,
        source_value: impl Fn(usize) -> Value,
    ) -> Option<RailGuess> {
        if !circuit.has_bsim4_only_rc_load() {
            return None;
        }
        let mut queue = std::collections::VecDeque::from([(0, false)]);
        let mut supply = 0.0;
        let sources = &circuit.voltage_sources;
        for (i, &node) in sources.node_pos.iter().enumerate() {
            let value = source_value(i);
            if sources.node_neg[i] != 0 || value < 0.0 || !value.is_finite() {
                return None;
            }
            if value != 0.0 {
                if supply != 0.0 && value != supply {
                    return None;
                }
                supply = value;
            }
            queue.push_back((node, value != 0.0));
        }
        if supply == 0.0 {
            return None;
        }
        #[derive(Clone, Copy)]
        enum Edge {
            Wire(usize),
            Channel(usize),
        }
        let mut edges = vec![Vec::new(); circuit.num_nodes() + 1];
        for r in &circuit.resistors.stamps {
            edges[r.pp.row].push(Edge::Wire(r.nn.row));
            edges[r.nn.row].push(Edge::Wire(r.pp.row));
        }
        let devices = &circuit.bsim4v8.devices;
        for (index, d) in devices.iter().enumerate() {
            if d.is_initially_off()
                || d.uses_trnqs()
                || d.core.model.rgate_mod > 1
                || d.core.model.rds_mod != 0
            {
                return None;
            }
            for node in [d.node_gate, d.node_source, d.node_drain] {
                edges[node].push(Edge::Channel(index));
            }
            if d.rbody_enabled() {
                for node in [d.node_bulk, d.node_source_body, d.node_drain_body] {
                    edges[d.node_bulk_external].push(Edge::Wire(node));
                }
            }
        }
        // Some extracted gate nets terminate only in gate electrodes.
        // With gate tunneling enabled their leakage, not a wire or channel,
        // sets the bias. Start those at the high rail. Exclude every wire
        // component that could carry an input, body bias or channel drive,
        // including feedback and gates with gate leakage disabled.
        let mut connected = vec![false; edges.len()];
        let mut pending: Vec<_> = queue.iter().map(|&(node, _)| node).collect();
        for d in devices {
            pending.extend([d.node_source, d.node_drain, d.node_bulk_external]);
            if d.core.model.igc_mod == 0 || d.core.model.igb_mod == 0 {
                pending.push(d.node_gate);
            }
        }
        while let Some(node) = pending.pop() {
            if std::mem::replace(&mut connected[node], true) {
                continue;
            }
            for &edge in &edges[node] {
                if let Edge::Wire(other) = edge {
                    pending.push(other);
                }
            }
        }
        let mut driven = true;
        for d in devices {
            if !connected[d.node_gate] {
                driven = false;
                queue.push_back((d.node_gate, true));
            }
        }
        let mut rail = vec![None; edges.len()];
        while let Some((node, high)) = queue.pop_front() {
            if let Some(previous) = rail[node] {
                if previous != high {
                    return None;
                }
                continue;
            }
            rail[node] = Some(high);
            for &edge in &edges[node] {
                match edge {
                    Edge::Wire(other) => queue.push_back((other, high)),
                    Edge::Channel(index) => {
                        let d = &devices[index];
                        let pmos = d.core.mtype < 0.0;
                        if rail[d.node_gate] == Some(!pmos) {
                            if rail[d.node_source] == Some(pmos) {
                                queue.push_back((d.node_drain, pmos));
                            } else if rail[d.node_drain] == Some(pmos) {
                                queue.push_back((d.node_source, pmos));
                            }
                        }
                    }
                }
            }
        }
        for d in devices {
            if rail[d.node_gate].is_none() || rail[d.node_bulk_external] != Some(d.core.mtype < 0.0)
            {
                return None;
            }
        }
        let mut voltages = vec![0.0; circuit.matrix_size()];
        for (v, high) in voltages.iter_mut().zip(&rail[1..]) {
            *v = match high {
                Some(true) => supply,
                Some(false) => 0.0,
                None => 0.5 * supply,
            };
        }
        Some(RailGuess { voltages, driven })
    }

    /// At zero bias an otherwise well-defined storage node can have an
    /// empty voltage column: for example I = k*V^3 has zero tangent there.
    /// A controlled current can still make the KCL row nonempty. Retry
    /// only the singular startup linearization, closing such columns in
    /// a copy. A zero result on every added diagonal means it carried no
    /// current. Newton still checks the original devices and physical KCL.
    fn transient_zero_column_seed(
        circuit: &CircuitData,
        matrix: &StaticMatrix,
        rhs: &[Value],
        solution: &[Value],
    ) -> Option<(Vec<Value>, Vec<usize>)> {
        let capacitors = &circuit.capacitors;
        let mut rows = Vec::new();
        for (i, stamp) in capacitors.stamps.iter().enumerate() {
            let row = match (stamp.pp.row, stamp.nn.row) {
                (0, n) | (n, 0) if n != 0 => n - 1,
                _ => continue,
            };
            if solution[row] == 0.
                && rhs[row] == 0.
                && capacitors.ic_branch_indices[i].is_none()
                && capacitors.value_expressions[i].is_none()
                && capacitors.capacitances[i].is_finite()
                && capacitors.capacitances[i] > 0.
                && matrix.column_is_deficient(row)
            {
                rows.push(row);
            }
        }
        if rows.is_empty() {
            return None;
        }
        rows.sort_unstable();
        rows.dedup();
        let candidate = matrix.solve_in_a_copy_with_diagonal(&rows, 1., rhs).ok()?;
        rows.iter()
            .all(|&row| candidate[row] == 0.)
            .then_some((candidate, rows))
    }

    fn solve_nonlinear_transient_op_from_start(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        start: TransientOpStart,
        hints: &StartupVoltageHints,
        node_constraints: &[StartupVoltageConstraint],
        abort: &dyn AbortSignal,
    ) -> Result<TransientOperatingPointSolution, SimulationError> {
        let TransientOpStart {
            time,
            guess: mut solution,
            current_seeded_inductors: mut use_transient_current_seed,
            projection,
        } = start;
        let node_hints = &hints.constraints;
        let size = circuit.matrix_size();
        let gmin_floor = if self.config.resolved_numerical_policy().nonlinear
            == NonlinearPolicy::Xyce
            && !node_hints.is_empty()
        {
            0.0
        } else {
            self.transient_operating_point_nodal_gmin_floor(circuit)
        };
        let junction_gmin = self.effective_device_junction_gmin(gmin_floor);

        Self::seed_node_voltage_hints(circuit, &mut solution, node_hints);

        solution = Self::sanitize_initial_guess(&solution, size);
        let mut nodeset_startup_solution = None;
        if hints.has_nodesets || !node_hints.is_empty() {
            match Self::with_nodeset_phase(circuit, hints.has_nodesets, |circuit| {
                self.solve_nodeset_held_startup(
                    circuit,
                    matrix,
                    &solution,
                    node_hints,
                    HeldStartup::Transient { time },
                    abort,
                )
            }) {
                Ok(nodeset_solution) => {
                    nodeset_startup_solution = Some(nodeset_solution.clone());
                    solution = nodeset_solution;
                }
                Err(err) if Self::is_recoverable_startup_error(&err) => {
                    if node_hints.is_empty() {
                        log::debug!(
                            "NODESET-constrained transient operating-point startup did not converge: {err}; continuing from hinted seed."
                        );
                    } else {
                        Self::warn_nodesets_not_held(circuit, node_hints, &err);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        self.prime_operating_point_seed(
            circuit,
            &solution,
            time,
            crate::xspice::AnalysisType::Transient,
        );

        let requires_conservative_nonlinear_limiting =
            circuit.requires_conservative_solution_damping();
        let mut rhs = vec![0.0; size];
        let mut raw_solution = Vec::with_capacity(size);
        let mut correction_rhs = Vec::new();
        let uses_direct_correction = self.requires_operating_point_correction_form(circuit);
        // The Xyce DC update test includes branch currents and cannot accept
        // the first Newton correction. Adding a large correction to the seed
        // can otherwise leave cancellation error in a tiny source current.
        let startup_seed = solution.clone();
        let mut damping_state = NewtonDampingState::default();
        let mut held_step_bound = damping::HeldStepBound::of(circuit);
        let junction_owns_steps = Self::junction_limiting_owns_newton_steps(circuit)
            || self.b3soi_limiter_owns_global_damping(circuit);
        let line_searches_veriloga_steps = !requires_conservative_nonlinear_limiting
            && !junction_owns_steps
            && circuit.has_veriloga_instance_without_limiting();
        // ngspice finds the DC and the transient operating point with the one
        // CKTop, so this Newton projects its iterates onto the same no-gain
        // box the DC one does, spanning the sources at `time`, unless the
        // start follows Xyce's unprojected Newton. An initial condition is a
        // source the box does not span: a constrained start keeps the
        // unprojected step, as the DC constrained startup does.
        let voltage_box =
            if node_constraints.is_empty() && projection == NoGainProjection::Projected {
                damping::NoGainVoltageBox::of_transient_operating_point(circuit, time)
            } else {
                None
            };
        // ngspice floors every NIiter call to 100 iterations (ITL1); the
        // per-iterate junction walk of pnjlim devices legitimately needs
        // tens of iterations on deep TTL chains before the residual settles.
        let tranop_max_iterations = if junction_owns_steps {
            self.continuation_iteration_budget(1, 100)
        } else {
            self.continuation_iteration_budget(1, 32)
        };

        let mut refines_solve = false;
        for iteration in 0..tranop_max_iterations {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            matrix.clear_values();
            rhs.fill(0.0);

            circuit.refresh_jiles_atherton_inductances(&solution);
            let currents = if use_transient_current_seed {
                Self::stamp_transient_current_seed_linear(
                    circuit, matrix, &mut rhs, time, gmin_floor, false,
                )
            } else {
                Self::stamp_transient_operating_point_linear(
                    circuit, matrix, &mut rhs, time, gmin_floor, false,
                )
            };
            self.try_stamp_operating_point_newton_system(
                circuit,
                matrix,
                (&mut rhs, currents),
                OperatingPointProbe {
                    solution: &solution,
                    time,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
                false,
                &mut correction_rhs,
            )?;
            Self::settle_compact_model_private_nodes(circuit, matrix, &rhs, gmin_floor)?;
            Self::apply_node_voltage_constraints_at(
                circuit,
                matrix,
                &mut rhs,
                node_constraints,
                &solution,
                uses_direct_correction,
            )?;

            let solve_result = if uses_direct_correction {
                Self::solve_direct_dc_correction(
                    matrix,
                    &rhs,
                    None,
                    &solution,
                    &mut raw_solution,
                    DcSolve::NewtonIteration,
                )
            } else {
                Self::solve_dc_newton_iteration(matrix, &rhs, &mut raw_solution)
                    .map_err(SimulationError::Solver)
            };
            let mut zero_columns = Vec::new();
            match solve_result {
                Ok(()) => {}
                Err(SimulationError::Solver(SolverError::SingularMatrix))
                    if gmin_floor == 0.
                        && node_constraints.is_empty()
                        && let Some((candidate, rows)) =
                            Self::transient_zero_column_seed(circuit, matrix, &rhs, &solution) =>
                {
                    zero_columns = rows;
                    raw_solution = candidate;
                    // The same zero-column test applies in correction
                    // coordinates: both the old voltage and its update
                    // must vanish. Restore absolute unknowns as usual.
                    if uses_direct_correction {
                        for (value, old) in raw_solution.iter_mut().zip(&solution) {
                            *value += old;
                        }
                    }
                }
                Err(err)
                    if !use_transient_current_seed
                        && circuit.has_xyce_core_inductors()
                        && matches!(
                            err,
                            SimulationError::Solver(crate::solver::SolverError::SingularMatrix)
                        ) =>
                {
                    // The regular transient operating-point equations retain
                    // ideal inductor shorts.  If that matrix is singular,
                    // switch the remainder of this startup walk to the
                    // canonical current-seeded transient equations; this is
                    // the same deterministic fallback used by the linear
                    // startup path and is only enabled for Xyce Core devices.
                    log::debug!(
                        "Xyce Core transient operating-point short solve failed ({err}); retrying with current-seeded startup equations"
                    );
                    use_transient_current_seed = true;
                    continue;
                }
                Err(err) => {
                    // A node with no DC path, such as a latch input reached
                    // only through a capacitor and a controlled-source sense,
                    // leaves the released equations singular: its NODESET is
                    // the only thing that defines it, so the converged NODESET
                    // startup is the operating point. A solvable released
                    // system that finds no equilibrium is still refused below.
                    if matches!(
                        err,
                        SimulationError::Solver(crate::solver::SolverError::SingularMatrix)
                    ) && let Some(values) = nodeset_startup_solution
                    {
                        log::debug!(
                            "Released transient operating-point matrix is singular after NODESET startup; using the NODESET startup state."
                        );
                        return Ok(TransientOperatingPointSolution {
                            values,
                            accepted_contract: None,
                        });
                    }
                    return Err(err);
                }
            }
            if refines_solve && !uses_direct_correction {
                self.refine_newton_solution(circuit, matrix, &rhs, &mut raw_solution);
            }
            let mut damped_solution;
            let mut blends_step = false;
            let new_solution = if !node_constraints.is_empty() && junction_owns_steps {
                // Hard clamps can produce enormous updates in the remaining
                // compact-model internal nodes. Bound the electrical step,
                // retaining device-local limiting's progress and the full
                // constrained residual/voltage/device acceptance checks.
                damped_solution = raw_solution.clone();
                held_step_bound.impose(&solution, &mut damped_solution);
                blends_step = damped_solution != raw_solution;
                &mut damped_solution
            } else if requires_conservative_nonlinear_limiting && !junction_owns_steps
                || line_searches_veriloga_steps
            {
                let has_b3soi_devices = circuit.has_b3soi_devices();
                let non_electrical_state_mask = circuit.non_electrical_state_mask();
                let merit = |trial: &[Value]| {
                    self.nonlinear_merit_with_startup_constraints(
                        circuit,
                        matrix,
                        OperatingPointProbe {
                            solution: trial,
                            time,
                            analysis: crate::xspice::AnalysisType::Transient,
                            junction_gmin,
                        },
                        node_constraints,
                        |circuit, matrix, rhs| {
                            circuit.refresh_jiles_atherton_inductances(trial);
                            if use_transient_current_seed {
                                Self::stamp_transient_current_seed_linear(
                                    circuit, matrix, rhs, time, gmin_floor, false,
                                )
                            } else {
                                Self::stamp_transient_operating_point_linear(
                                    circuit, matrix, rhs, time, gmin_floor, false,
                                )
                            }
                        },
                    )
                };
                damped_solution = if line_searches_veriloga_steps {
                    self.line_search_veriloga_step(&solution, &raw_solution, merit)
                } else {
                    self.apply_damping_strategy_for_circuit(
                        has_b3soi_devices,
                        &non_electrical_state_mask,
                        DampingStep {
                            old: &solution,
                            proposal: &raw_solution,
                            damping_state: &mut damping_state,
                        },
                        junction_owns_steps,
                        merit,
                    )
                };
                blends_step = damped_solution != raw_solution;
                &mut damped_solution
            } else {
                &mut raw_solution
            };
            if blends_step {
                circuit.enforce_ideal_voltage_constraints(new_solution, time)?;
            }
            Self::reset_nonfinite_values(new_solution);
            if let Some(voltage_box) = &voltage_box {
                voltage_box.project(new_solution);
            }
            Self::enforce_node_voltage_hints(circuit, matrix, new_solution, node_constraints);

            let voltage_converged =
                self.dc_newton_update_convergence_met(
                    &solution,
                    new_solution,
                    &startup_seed,
                    circuit.num_nodes(),
                    iteration,
                ) && self.nature_update_converged(circuit, &solution, new_solution);
            self.update_device_states_for_operating_point(
                circuit,
                matrix.team(),
                OperatingPointProbe {
                    solution: new_solution,
                    time,
                    analysis: crate::xspice::AnalysisType::Transient,
                    junction_gmin,
                },
            );
            let device_converged = self.devices_converged_after_solve(
                circuit,
                matrix,
                &rhs,
                &new_solution[..],
                voltage_converged,
            );
            let nonlinear_residual_converged = if !voltage_converged || !device_converged {
                false
            } else if node_constraints.is_empty() {
                zero_columns.iter().all(|&row| new_solution[row] == 0.)
                    && self.nonlinear_residual_converged_with_linear_stamp_for_operating_point(
                        circuit,
                        matrix,
                        OperatingPointProbe {
                            solution: new_solution,
                            time,
                            analysis: crate::xspice::AnalysisType::Transient,
                            junction_gmin,
                        },
                        |circuit, matrix, rhs| {
                            // The fixed-point check factors the Jacobian
                            // again. Close the same columns in its scratch
                            // matrix. Their exact zero voltage leaves the
                            // physical current residual unchanged.
                            for &row in &zero_columns {
                                matrix.add(row, row, 1.);
                            }
                            circuit.refresh_jiles_atherton_inductances(new_solution);
                            if use_transient_current_seed {
                                Self::stamp_transient_current_seed_linear(
                                    circuit, matrix, rhs, time, gmin_floor, false,
                                )
                            } else {
                                Self::stamp_transient_operating_point_linear(
                                    circuit, matrix, rhs, time, gmin_floor, false,
                                )
                            }
                        },
                    )
            } else {
                self.constrained_transient_op_residual_converged(
                    circuit,
                    matrix,
                    new_solution,
                    time,
                    node_constraints,
                    TransientOpConductances {
                        nodal_gmin: gmin_floor,
                        junction_gmin,
                        use_transient_current_seed,
                    },
                )?
            };
            refines_solve = voltage_converged && device_converged && !nonlinear_residual_converged;

            std::mem::swap(&mut solution, new_solution);
            if voltage_converged && device_converged && nonlinear_residual_converged {
                let linear_system = if use_transient_current_seed {
                    TransientOperatingPointLinearSystem::CurrentSeededInductors
                } else {
                    TransientOperatingPointLinearSystem::IdealInductorShorts
                };
                return Ok(TransientOperatingPointSolution {
                    values: solution,
                    accepted_contract: node_constraints.is_empty().then_some(
                        AcceptedTransientOperatingPointContract {
                            linear_system,
                            nodal_gmin: gmin_floor,
                            junction_gmin: Some(junction_gmin),
                        },
                    ),
                });
            }
        }

        Err(SimulationError::ConvergenceFailed(tranop_max_iterations))
    }
}

/// Where static CMOS starts its operating point: every node at the level its
/// supplies give it.
struct RailGuess {
    voltages: Vec<Value>,
    /// Whether the supplies drive every gate. The levels then follow from them
    /// alone, and no other state of the circuit agrees with its logic.
    driven: bool,
}

/// Where a transient operating-point Newton solve starts: the analysis time,
/// the initial guess, and whether ideal inductor shorts give way to the
/// current-seeded startup equations.
struct TransientOpStart {
    time: Value,
    guess: Vec<Value>,
    current_seeded_inductors: bool,
    projection: NoGainProjection,
}

/// Whether an operating-point Newton projects its iterates onto the no-gain
/// box ([`damping::NoGainVoltageBox`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoGainProjection {
    /// RSpice's own Newton: every iterate is projected into the box.
    Projected,
    /// Xyce's DCOP Newton takes the full limited step, and the Xyce policy's
    /// zero start follows it. Projection keeps every solution, but it moves
    /// the path, and a multistable circuit can then settle in another of its
    /// operating points: CircuitSim90's SEU latch settles in the state
    /// opposite Xyce's.
    Unprojected,
}

/// Which operating point a held startup solves.
#[derive(Clone, Copy, Debug)]
enum HeldStartup {
    Dc,
    /// A transient's operating point at `time`.
    Transient {
        time: Value,
    },
}

/// One stage of a held solve: its nodal conductance to ground, the floor when
/// `None`, and its Newton budget.
#[derive(Clone, Copy, Debug)]
struct ConstrainedStage {
    nodal_gmin: Option<Value>,
    max_iterations: usize,
}

#[cfg(test)]
mod correction_constraint_tests {
    use super::*;

    fn bsim4_inverters(extra: &str) -> CircuitData {
        let deck = format!(
            "BSIM4 two-stage buffer\n\
             Vdd supply 0 1.8\nVin input 0 DC 1.8 PWL(0 0 1n 1.8)\n\
             M1 first input 0 0 n L=1u W=10u\n\
             M2 supply input first supply p L=1u W=10u\n\
             Rwire first second 3\nCwire second 0 10f\n\
             M3 0 second output 0 n L=1u W=10u\n\
             M4 output second supply supply p L=1u W=10u\n\
             .model n nmos level=54 rbodymod=1\n\
             .model p pmos level=54 rbodymod=2\n{extra}\n.end\n"
        );
        let netlist = crate::netlist::Netlist::parse(&deck).unwrap();
        Engine::default().build_circuit(&netlist).unwrap()
    }

    fn rails_at(circuit: &CircuitData, time: Value) -> Option<RailGuess> {
        Engine::bsim4_rail_guess(circuit, |source| {
            circuit.voltage_sources.transient_value_at(source, time)
        })
    }

    #[test]
    fn bsim4_seed_follows_waveform_rails_in_both_channel_directions() {
        let circuit = bsim4_inverters("");
        for (time, input, inverted) in [(0.0, 0.0, 1.8), (1e-9, 1.8, 0.0)] {
            let rails = rails_at(&circuit, time).unwrap();
            assert!(rails.driven);
            let guess = rails.voltages;
            let voltage = |name| guess[circuit.get_node_by_name(name).unwrap() - 1];
            assert_eq!(voltage("input"), input);
            assert_eq!(voltage("first"), inverted);
            assert_eq!(voltage("second"), inverted);
            assert_eq!(voltage("output"), input);
            for d in &circuit.bsim4v8.devices {
                let body = if d.core.mtype < 0.0 { 1.8 } else { 0.0 };
                for node in [d.node_bulk, d.node_drain_body, d.node_source_body] {
                    assert_eq!(guess[node - 1], body);
                }
            }
        }
    }

    #[test]
    fn bsim4_seed_distinguishes_gate_leakage_from_feedback() {
        let inverter = |extra| {
            let deck = format!(
                "BSIM4 inverter\n\
                 Vdd supply 0 1.8\n\
                 M1 output gate 0 0 n L=1u W=10u\n\
                 M2 output gate supply supply p L=1u W=10u\n\
                 Cinput gate 0 1p\n\
                 .model n nmos level=54 igcmod=1 igbmod=1\n\
                 .model p pmos level=54 igcmod=1 igbmod=1\n{extra}\n.end\n"
            );
            let netlist = crate::netlist::Netlist::parse(&deck).unwrap();
            Engine::default().build_circuit(&netlist).unwrap()
        };
        let circuit = inverter("");
        let rails = rails_at(&circuit, 0.0).unwrap();
        assert!(!rails.driven);
        let guess = rails.voltages;
        assert_eq!(guess[circuit.get_node_by_name("gate").unwrap() - 1], 1.8);
        assert_eq!(guess[circuit.get_node_by_name("output").unwrap() - 1], 0.0);
        assert!(rails_at(&inverter("Rfeedback gate output 10"), 0.0).is_none());
    }

    #[test]
    fn bsim4_seed_declines_ambiguous_or_non_cmos_networks() {
        for extra in [
            "Rconflict output supply 5",
            "Vanalog other 0 0.9",
            "M5 first floating 0 0 n L=1u W=10u",
            "Ibias supply output 1u",
            "Cinitial output 0 1p IC=0.7",
        ] {
            let circuit = bsim4_inverters(extra);
            assert!(rails_at(&circuit, 0.0).is_none(), "{extra}");
        }
    }

    /// Both operating points of a driven network settle from its logic levels,
    /// in fewer iterations than from the linear start and in the same state.
    #[test]
    fn driven_cmos_settles_from_its_logic_levels() {
        use crate::abort_signal::NoAbort;
        let engine = Engine::default();
        let solved = |solve: &dyn Fn(&mut CircuitData, &mut StaticMatrix) -> Vec<Value>| {
            let mut circuit = bsim4_inverters("");
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let before = engine.convergence_quality().total_iterations;
            let solution = solve(&mut circuit, &mut matrix);
            let nodes = solution[..circuit.num_nodes()].to_vec();
            (
                nodes,
                engine.convergence_quality().total_iterations - before,
            )
        };
        let hints = StartupVoltageHints::default();
        let (expected, from_linear) = solved(&|circuit, matrix| {
            let size = circuit.matrix_size();
            let guess = engine.robust_operating_point_initial_guess(circuit, matrix, size);
            engine
                .solve_nonlinear_with_guess_and_abort(circuit, matrix, Some(&guess), &NoAbort)
                .unwrap()
        });
        let dc = solved(&|circuit, matrix| {
            engine
                .solve_nonlinear_with_node_hints_and_abort(circuit, matrix, &hints, &NoAbort)
                .unwrap()
        });
        let transient = solved(&|circuit, matrix| {
            engine
                .solve_nonlinear_transient_op_with_node_hints_and_abort(
                    circuit,
                    matrix,
                    1e-9,
                    &hints,
                    &[],
                    &NoAbort,
                )
                .unwrap()
                .values
        });
        for (nodes, iterations) in [dc, transient] {
            assert!(iterations < from_linear, "{iterations} of {from_linear}");
            for (node, (value, expected)) in nodes.iter().zip(&expected).enumerate() {
                // Each solve ends within the Newton tolerance of the solution.
                let tolerance = 2.0 * (engine.voltage_reltol() * 1.8 + engine.voltage_abstol());
                assert!(
                    (value - expected).abs() <= tolerance,
                    "node {node}: {value} for {expected}"
                );
            }
        }
    }

    #[test]
    fn newton_loops_see_an_abort_within_one_iteration() {
        use crate::abort_signal::CountingAbort;
        use crate::engine::convergence::fallback::CorrectorSeedMode;
        use crate::netlist::Netlist;
        // A diode driven hard from a zero seed needs many limited Newton
        // iterations, so both loops are still working when the stop arrives.
        let netlist = Netlist::parse(
            "abort poll\nV1 a 0 100\nR1 a b 1\nD1 b 0 dmod\n.model dmod D(IS=1e-14)\n.end\n",
        )
        .unwrap();
        for route in ["direct", "corrector"] {
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let mut circuit = engine.build_circuit(&netlist).unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let zero = vec![0.0; circuit.matrix_size()];
            // The first poll opens the first iteration; the second, which
            // reports the stop, must be the one that opens the next.
            let abort = CountingAbort::new(1);
            let result = match route {
                "direct" => engine.solve_nonlinear_with_guess_and_abort(
                    &mut circuit,
                    &mut matrix,
                    Some(&zero),
                    &abort,
                ),
                _ => engine
                    .solve_scaled_nonlinear_corrector_with_seed_mode(
                        &mut circuit,
                        &mut matrix,
                        1.0,
                        CorrectorRun {
                            initial_solution: &zero,
                            damping_state: &mut NewtonDampingState::default(),
                            max_iterations: 100,
                        },
                        &abort,
                        CorrectorSeedMode::Limited,
                    )
                    .map(|(solution, _, _)| solution),
            };
            assert!(
                matches!(result, Err(SimulationError::Aborted)),
                "{route}: {result:?}"
            );
            assert_eq!(abort.polls_after_abort(), 0, "{route}");
            assert_eq!(
                engine.convergence_quality().total_iterations,
                1,
                "{route}: Newton iterations run before the stop was seen"
            );
        }
    }

    fn operating_point(deck: &str) -> Vec<(String, Value)> {
        let netlist = crate::netlist::Netlist::parse(deck).unwrap();
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let result = engine.run_dc_op(&netlist).unwrap();
        result
            .node_names
            .iter()
            .cloned()
            .zip(result.node_voltages.iter().copied())
            .collect()
    }

    fn voltage(point: &[(String, Value)], node: &str) -> Value {
        point
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(node))
            .map(|&(_, value)| value)
            .unwrap()
    }

    /// A loop of gain 1e4 holds the drain of a power MOSFET at 10 V. Its
    /// output is 1e4 times a drain voltage rounded at 2 fV: recomputed after
    /// a solve, it left 20 pV across the gate resistor and a gate current
    /// above ABSTOL, so no walk could finish below a few ohms.
    #[test]
    fn a_high_gain_loop_solves_through_any_gate_resistance() {
        let mut failed = Vec::new();
        for resistance in [0.1, 0.5, 1.0, 1.58, 2.0, 10.0] {
            for temperature in [-55, 25, 150] {
                let deck = format!(
                    "* loop\n.model power VDMOS(VTO=2.364 KP=344.1m LAMBDA=2m THETA=215.1m\n\
                     + MTRIODE=1.583 KSUBTHRES=197.4m RD=273.3m TRD1=15.94m TRD2=69u RS=287.3m\n\
                     + VTOTC=-3.621m IS=1.14p N=1.147 RB=137.5m BV=65.8 IBV=10u RG={resistance})\n\
                     ID 0 d 0.2\nVR r 0 10\nEG g 0 d r 1e4\nM1 d g 0 0 power\n\
                     .temp {temperature}\n.op\n.end\n"
                );
                let netlist = crate::netlist::Netlist::parse(&deck).unwrap();
                let engine = Engine::default().resolved_for_netlist(&netlist);
                let mut circuit = engine.build_circuit(&netlist).unwrap();
                let mut matrix = engine.build_matrix(&circuit).unwrap();
                circuit.link_indices(&matrix);
                let drain = circuit.get_node_by_name("d").unwrap() - 1;
                let transient = engine.solve_nonlinear_transient_op_with_node_hints_and_abort(
                    &mut circuit,
                    &mut matrix,
                    0.0,
                    &StartupVoltageHints {
                        constraints: Vec::new(),
                        has_nodesets: false,
                    },
                    &[],
                    &crate::NoAbort,
                );
                let direct = engine.run_dc_op(&netlist).map(|result| {
                    let names = result.node_names.iter();
                    voltage(
                        &names.cloned().zip(result.node_voltages).collect::<Vec<_>>(),
                        "d",
                    )
                });
                let solved = [
                    ("DC", direct),
                    ("transient", transient.map(|point| point.values[drain])),
                ];
                for (analysis, drain) in solved {
                    match drain {
                        Ok(drain) if (drain - 10.0).abs() < 1e-3 => {}
                        other => failed.push(format!(
                            "{analysis}, {resistance} ohm, {temperature} C: {other:?}"
                        )),
                    }
                }
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// ngspice solves its operating point at CKTdiagGmin = 0, so a current
    /// into a resistor gives I*R exactly (its lib-processing/scope-3 deck
    /// checks 47.666666666666666 V this way), and a node fed only by a
    /// junction's leakage takes the value the junction and its own GMIN
    /// give it.
    #[test]
    fn an_operating_point_that_solves_without_the_nodal_floor_carries_none() {
        let point = operating_point("exact\nI1 0 n 1m\nR1 n 0 47.666666666666666k\n.op\n.end\n");
        let exact = 47.666666666666666;
        let value = voltage(&point, "n");
        assert!((value - exact).abs() <= 1e-13 * exact, "V(n) = {value}");

        // 5 V across a reverse-biased diode (IS = 1e-14 A, GMIN = 1e-12 S)
        // into 100 GOhm: V(n) = (5 GMIN + IS) / (1/R + GMIN), and ngspice-46
        // prints 4.554545e-01.
        let point = operating_point(
            "leak\nV1 a 0 5\nD1 n a dm\nR1 n 0 1e11\n.model dm d is=1e-14\n.op\n.end\n",
        );
        let exact = (5.0 * 1e-12 + 1e-14) / (1e-11 + 1e-12);
        let value = voltage(&point, "n");
        assert!((value - exact).abs() <= 1e-7 * exact, "V(n) = {value}");
    }

    /// A node only the floor defines, here one between two capacitors,
    /// leaves the system singular without it; ngspice warns "singular matrix:
    /// check node" there, and the solve goes on at the floor. The node then
    /// takes the voltage its capacitors share charging up from rest, half of
    /// V(b): QSPICE gives 0.25 and 0.31472, Xyce and ngspice-46 the same.
    #[test]
    fn a_node_only_the_nodal_floor_defines_takes_its_charge_neutral_voltage() {
        for deck in [
            "floating linear\nV1 a 0 1\nR1 a b 1k\nR2 b 0 1k\nC1 b c 1p\nC2 c 0 1p\n.op\n.end\n",
            "floating nonlinear\nV1 a 0 1\nR1 a b 1k\nD1 b 0 dm\nC1 b c 1p\nC2 c 0 1p\n\
             .model dm d is=1e-14\n.op\n.end\n",
        ] {
            let point = operating_point(deck);
            let (b, c) = (voltage(&point, "b"), voltage(&point, "c"));
            assert!(b > 0.4, "{deck}: {point:?}");
            assert!((c - 0.5 * b).abs() <= 1e-12, "{deck}: {point:?}");
        }
    }

    #[test]
    fn independent_and_constant_behavioral_currents_cancel_before_rounding() {
        for (input, load, sign) in [("0 a", "a 0", 1.), ("a 0", "0 a", -1.)] {
            for split in [false, true] {
                let opposing = if split {
                    format!("B1 {load} I=60\nB2 {load} I=40")
                } else {
                    format!("B1 {load} I=100")
                };
                let deck = crate::Netlist::parse(&format!(
                    "mixed currents\nI1 {input} 100\nI2 {input} 1f\n{opposing}\nR1 a 0 1e15\n.options gmin=0 abstol=1e-18\n.op\n.end"
                )).unwrap();
                let engine = Engine::default().resolved_for_netlist(&deck);
                let op = engine.run_dc_op(&deck).unwrap();
                assert!((op.try_voltage_named("a").unwrap() - sign).abs() < 1e-10);
                let sweep = engine
                    .run_dc_sweep(&deck, "I2", 1e-15, 2e-15, 1e-15)
                    .unwrap();
                assert_eq!(sweep.len(), 2);
                for (level, point) in sweep {
                    let value = point.try_voltage_named("a").unwrap();
                    assert!(
                        (value - sign * level * 1e15).abs() < 1e-10,
                        "{level} {value}"
                    );
                }
            }
            // A small B source must survive too. An unrelated island
            // exercises the physical residual probe on the same circuit.
            let point = operating_point(&format!(
                "mixed B remainder\nI1 {load} 100\nB1 {input} I=100\nB2 {input} I=1e-15\nR1 a 0 1e15\nC1 x 0 1n\n.options abstol=1e-18\n.op\n.end\n"
            ));
            assert!((voltage(&point, "a") - sign).abs() < 1e-10, "{point:?}");
        }
    }

    #[test]
    fn transient_mixed_currents_keep_the_remainder_of_the_independent_sum() {
        for (input, load, sign) in [("0 a", "a 0", 1.), ("a 0", "0 a", -1.)] {
            for extra in ["", "D1 aux 0 junction\nR2 aux 0 1k\n.model junction D"] {
                let deck = crate::Netlist::parse(&format!(
                    "mixed current waveforms\nI1 {input} 10\nI2 {input} PWL(0 10f 1n 20f 2n 0)\nB1 {load} I=10\nR1 a 0 1e14\n{extra}\n.options abstol=1e-19 reltol=1e-7\n.tran 0.1n 2n uic\n.end"
                )).unwrap();
                let engine = Engine::default().resolved_for_netlist(&deck);
                let result = engine.run_tran(&deck, 2e-9, 1e-10).unwrap();
                for (index, &time) in result.time.iter().enumerate().skip(1) {
                    let ns = time * 1e9;
                    let expected = sign * if ns <= 1. { 1. + ns } else { 4. - 2. * ns };
                    let actual = result.try_voltage_at_named("a", index).unwrap();
                    assert!(
                        (actual - expected).abs() < 1e-9,
                        "{time} {actual} vs {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn transient_startup_closes_a_zero_tangent_without_sinking_an_unbalanced_current() {
        let engine = Engine::default();
        for (bias, law, valid) in [("0", "V(out)^3", true), ("1", "0*V(out)", false)] {
            let deck = crate::Netlist::parse(&format!(
                "storage node\nV1 drive 0 {bias}\nR1 drive 0 1k\nF1 out 0 V1 2\nC1 out 0 2p\nB1 out 0 I={{.001*({law})}}\nIref 0 weak 10f\nRref weak 0 1e14\n.options gmin=0 abstol=1e-19\n.end\n"
            )).unwrap();
            let result = engine.run_tran(&deck, 2e-12, 1e-12);
            if valid {
                let point = result.unwrap();
                assert_eq!(point.try_voltage_at_named("out", 0), Some(0.));
                assert!((point.try_voltage_at_named("weak", 0).unwrap() - 1.).abs() < 1e-10);
            } else {
                assert!(result.is_err(), "temporary rank repair absorbed a current");
            }
        }
    }

    #[test]
    fn floating_resistors_and_voltage_sources_leave_grounded_bias_unshunted() {
        for extra in ["", "R2 n m 1k", "R2 n m 1m", "V2 n m 2"] {
            let point = operating_point(&format!(
                "local floor\nI1 0 a 10f\nR1 a 0 1e14\n{extra}\n.options abstol=1e-19 reltol=1e-7\n.op\n.end\n"
            ));
            assert!(
                (voltage(&point, "a") - 1.).abs() < 1e-10,
                "{extra}: {point:?}"
            );
            if extra.starts_with('V') {
                assert!((voltage(&point, "n") - voltage(&point, "m") - 2.).abs() < 1e-10);
            }
        }
        let inconsistent =
            crate::Netlist::parse("missing return\nI1 0 a 1m\nR1 a b 1k\n.op\n.end\n").unwrap();
        assert!(Engine::default().run_dc_op(&inconsistent).is_err());
    }

    /// A transistor whose base sits behind 220 Ohm on a 5 V drive, over a
    /// collector at ground beside a 100 GOhm divider. The linear seed leaves
    /// the base at the drive, 5 V over the collector.
    const DRIVEN_BJT_DECK: &str = "driven bjt\nV1 a 0 5\nR1 a b 220\nQ1 c b 0 qm\nR2 c 0 50\nR3 c d 1e11\nR4 d 0 1e11\n\
         .model qm NPN(IS=1.3e-14 BF=150 NF=0.9 NR=0.99 RB=6.848 IRB=0.004878 ISE=5e-15 NE=1.3 BR=8.5 ISC=3e-13 NC=1.484 VAF=80 VAR=14 IKF=0.9 IKR=0.11)\n.end\n";

    /// The transient operating point of [`DRIVEN_BJT_DECK`] under the selected policy:
    /// V(b) and V(c), and the Newton iterations the solve took.
    fn driven_bjt_transient_operating_point(
        policy: crate::config::NumericalPolicy,
    ) -> ([Value; 2], usize) {
        use crate::engine::SimulationConfig;
        use crate::netlist::Netlist;
        let netlist = Netlist::parse(DRIVEN_BJT_DECK).unwrap();
        let engine = Engine::new(SimulationConfig {
            numerical_policy: Some(policy),
            ..Default::default()
        })
        .resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let point = engine
            .solve_nonlinear_transient_op_with_node_hints_and_abort(
                &mut circuit,
                &mut matrix,
                0.0,
                &StartupVoltageHints {
                    constraints: Vec::new(),
                    has_nodesets: false,
                },
                &[],
                &crate::NoAbort,
            )
            .unwrap_or_else(|error| panic!("{policy:?} transient operating point: {error}"));
        let voltage = |node| point.values[circuit.get_node_by_name(node).unwrap() - 1];
        (
            [voltage("b"), voltage("c")],
            engine.convergence_quality().total_iterations,
        )
    }

    /// The base-collector conductance at the linear seed leaves the matrix
    /// singular beside the divider. Xyce 7.10 starts its tran OP from zero:
    /// V(b) = 0.834811494, V(c) = -0.0647992803.
    #[test]
    fn xyce_transient_operating_point_policy_starts_from_zero() {
        let (values, _) =
            driven_bjt_transient_operating_point(crate::config::NumericalPolicy::XYCE);
        for (value, xyce) in values.into_iter().zip([0.834811494, -0.0647992803]) {
            assert!(
                (value - xyce).abs() <= 1e-3 * xyce.abs() + 1e-6,
                "{values:?}, Xyce {xyce}"
            );
        }
    }

    /// ngspice's first transient-OP load of a transistor is its MODEINITJCT
    /// load, `vbe = tVcrit, vbc = 0` whatever the solution vector holds
    /// (bjtload.c:253-257). Linearized at the seed's 5 V `vbc` instead, the
    /// first load overflows. ngspice-46 reaches V(b) = 0.8348307,
    /// V(c) = -0.0648011 in 11 iterations.
    #[test]
    fn a_transient_operating_point_opens_a_bjt_on_its_initial_junction_bias() {
        let (values, iterations) =
            driven_bjt_transient_operating_point(crate::config::NumericalPolicy::NGSPICE);
        for (value, ngspice) in values.into_iter().zip([0.8348307, -0.0648011]) {
            assert!(
                (value - ngspice).abs() <= 1e-3 * ngspice.abs() + 1e-6,
                "{values:?}, ngspice {ngspice}"
            );
        }
        assert!(
            iterations <= 22,
            "{iterations} Newton iterations, ngspice 11"
        );
    }

    /// With NF = 0.9 below NR = 0.99, [`DRIVEN_BJT_DECK`]'s saturated
    /// transistor draws collector current at vce = 0, and its collector
    /// settles below ground, outside the 0 to 5 V its sources span. ngspice-46
    /// reaches V(b) = 0.8348307, V(c) = -0.0648011 in 11 iterations. Held to
    /// the sources' range, the collector stopped at 0 V with a 0.19 A KCL
    /// residual until the residual-stall polish found the root.
    #[test]
    fn an_operating_point_lets_a_saturated_collector_settle_below_ground() {
        use crate::engine::SimulationConfig;
        use crate::netlist::Netlist;
        let netlist = Netlist::parse(DRIVEN_BJT_DECK).unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Ngspice,
            ..Default::default()
        })
        .resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let solution = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .unwrap();
        let voltage = |node| solution[circuit.get_node_by_name(node).unwrap() - 1];
        let values = [voltage("b"), voltage("c")];
        for (value, ngspice) in values.into_iter().zip([0.8348307, -0.0648011]) {
            assert!(
                (value - ngspice).abs() <= 1e-3 * ngspice.abs() + 1e-6,
                "{values:?}, ngspice {ngspice}"
            );
        }
        let iterations = engine.convergence_quality().total_iterations;
        assert!(
            iterations <= 12,
            "{iterations} Newton iterations, ngspice 11"
        );
    }

    #[test]
    fn voltage_correction_clamps_retain_small_branch_currents() {
        let mut circuit = CircuitData::new();
        let a = circuit.get_or_create_node("a");
        let b = circuit.get_or_create_node("b");
        let mut matrix = StaticMatrix::from_triplets(
            2,
            4,
            &[
                (0, 0, 2.0),
                (0, 1, -2.0),
                (0, 2, 1.0),
                (0, 3, -1.0),
                (1, 0, -2.0),
                (1, 1, 2.0),
            ],
        )
        .unwrap();
        let anchor = [0.7, 0.3, 1e-10, 2e-10];
        let constraints = [
            StartupVoltageConstraint {
                positive: a,
                negative: 0,
                voltage: 0.7,
            },
            StartupVoltageConstraint {
                positive: b,
                negative: a,
                voltage: -0.2,
            },
        ];
        let mut rhs = [123.0, 456.0];
        Engine::apply_node_voltage_correction_constraints(
            &circuit,
            &mut matrix,
            &mut rhs,
            &constraints,
            &anchor,
        )
        .unwrap();
        assert_eq!(
            rhs[0], 1e-10,
            "held branch currents must survive the stiff clamp"
        );
        assert!((rhs[1] - 0.2).abs() < 1e-15);
        assert_eq!(
            matrix.row_product_from_column(0, 2, &anchor).unwrap(),
            -1e-10
        );
        assert_eq!(
            matrix
                .row_product_from_column(1, 0, &[1.0, 0.0, 0.0, 0.0])
                .unwrap(),
            0.0
        );
    }

    /// Ground holding one node of a difference holds the other against
    /// ground too, even when only the other row carries a branch current and
    /// would otherwise keep the group's summed current balance.
    #[test]
    fn a_difference_from_a_grounded_node_is_held_against_ground() {
        let mut circuit = CircuitData::new();
        let a = circuit.get_or_create_node("a");
        let b = circuit.get_or_create_node("b");
        let mut matrix = StaticMatrix::from_triplets(
            2,
            4,
            &[
                (0, 0, 2.0),
                (0, 1, -2.0),
                (1, 0, -2.0),
                (1, 1, 2.0),
                (1, 2, 1.0),
                (1, 3, -1.0),
            ],
        )
        .unwrap();
        let anchor = [0.7, 0.3, 1e-10, 2e-10];
        let constraints = [
            StartupVoltageConstraint {
                positive: a,
                negative: 0,
                voltage: 0.7,
            },
            StartupVoltageConstraint {
                positive: b,
                negative: a,
                voltage: -0.2,
            },
        ];
        let mut rhs = [123.0, 456.0];
        Engine::apply_node_voltage_correction_constraints(
            &circuit,
            &mut matrix,
            &mut rhs,
            &constraints,
            &anchor,
        )
        .unwrap();
        let entry = |row, column| {
            let mut unit = [0.0; 4];
            unit[column] = 1.0;
            matrix.row_product_from_column(row, 0, &unit).unwrap()
        };
        assert_eq!([entry(0, 0), entry(0, 1)], [1.0, 0.0]);
        assert_eq!(rhs[0], 0.0);
        let stiff = Engine::NODE_VOLTAGE_CLAMP_CONDUCTANCE;
        assert_eq!([entry(1, 0), entry(1, 1)], [0.0, stiff]);
        assert!((rhs[1] - stiff * 0.2).abs() <= stiff * 1e-15, "{}", rhs[1]);
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod nodeset_phase_tests {
    use super::*;
    use crate::NoAbort;
    use crate::device::veriloga::{Compiler, VerilogADevice};

    fn circuit(analysis: u8) -> (Engine, CircuitData, StaticMatrix, usize, usize) {
        let source = r#"module nodeset_probe(hint,out);
inout hint,out; electrical hint,out;
real starts;
analog initial starts=starts+1;
analog begin
  I(hint)<+V(hint);
  I(out)<+V(out)-(starts+analysis("nodeset")+0.1*analysis("static")
      +0.01*analysis("dc")+0.001*analysis("ic")+0.0001*analysis("ac")
      +0.00001*analysis("noise")+0.000001*analysis("tran"));
end
endmodule"#;
        circuit_from_source(source, analysis)
    }

    fn circuit_from_source(
        source: &str,
        analysis: u8,
    ) -> (Engine, CircuitData, StaticMatrix, usize, usize) {
        let compiler = Compiler::default();
        let model = compiler.compile(source).unwrap();
        let canonical = compiler.compile_canonical_ir(source).unwrap();
        let mut circuit = CircuitData::new();
        let hint = circuit.get_or_create_node("hint");
        let out = circuit.get_or_create_node("out");
        circuit.add_veriloga_device(
            VerilogADevice::try_new_with_canonical_ir("x1", model, &canonical, &[hint, out])
                .unwrap(),
        );
        circuit
            .begin_veriloga_analysis_in_phase(
                analysis,
                rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium,
            )
            .unwrap();
        let engine = Engine::default();
        let matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        (engine, circuit, matrix, hint, out)
    }

    #[test]
    fn exhausted_equilibrium_iterations_do_not_accept_the_nodeset_solution() {
        let source = r#"module nodeset_no_equilibrium(hint,out);
inout hint,out; electrical hint,out;
analog begin
    I(hint)<+V(hint);
    if (analysis("nodeset")) I(out)<+V(out)-1;
    else I(out)<+(V(out)>=0 ? V(out)+1 : V(out)-1);
end
endmodule"#;
        let (engine, mut circuit, mut matrix, _, _) = circuit_from_source(source, 2);
        let result = engine.solve_nonlinear_transient_op_with_node_hints_and_abort(
            &mut circuit,
            &mut matrix,
            0.0,
            &StartupVoltageHints {
                constraints: Vec::new(),
                has_nodesets: true,
            },
            &[],
            &NoAbort,
        );
        // The final equation has unit slope in both branches, so Newton
        // exhausts its budget rather than failing a singular linear solve.
        assert!(matches!(result, Err(SimulationError::ConvergenceFailed(_))));
    }

    #[test]
    fn nodeset_interval_restores_physical_analysis_and_initializer_state() {
        for (analysis, expected) in [
            (0, 1.11),
            (1, 1.1001),
            (2, 1.101001),
            (3, 1.10001),
            (4, 1.101),
        ] {
            let (engine, mut circuit, mut matrix, hint, out) = circuit(analysis);
            let constraints = [StartupVoltageConstraint {
                positive: hint,
                negative: 0,
                voltage: 0.25,
            }];
            let seed = vec![0.0; circuit.matrix_size()];
            let constrained = Engine::with_nodeset_phase(&mut circuit, true, |circuit| {
                if analysis == 2 {
                    engine.solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
                        circuit,
                        &mut matrix,
                        0.0,
                        &seed,
                        &constraints,
                        &NoAbort,
                    )
                } else {
                    engine.solve_nonlinear_dc_startup_with_constraints_and_abort(
                        circuit,
                        &mut matrix,
                        &seed,
                        &constraints,
                        &NoAbort,
                    )
                }
            })
            .unwrap();
            assert!(
                (constrained[out - 1] - (expected + 1.0)).abs() < 1e-8,
                "analysis={analysis}: {constrained:?}"
            );
            let final_point = engine
                .solve_nonlinear_dc_startup_with_constraints_and_abort(
                    &mut circuit,
                    &mut matrix,
                    &constrained,
                    &[],
                    &NoAbort,
                )
                .unwrap();
            assert!(
                (final_point[out - 1] - expected).abs() < 1e-8,
                "analysis={analysis}: {final_point:?}"
            );
        }
    }

    #[test]
    fn rejected_nodeset_interval_restores_phase() {
        let (engine, mut circuit, mut matrix, _, out) = circuit(2);
        let error = Engine::with_nodeset_phase(&mut circuit, true, |_| {
            Err::<(), _>(SimulationError::Aborted)
        })
        .unwrap_err();
        assert!(matches!(error, SimulationError::Aborted));
        let seed = vec![0.0; circuit.matrix_size()];
        let solution = engine
            .solve_nonlinear_transient_op_startup_with_guess_and_hints_abort(
                &mut circuit,
                &mut matrix,
                0.0,
                &seed,
                &[],
                &NoAbort,
            )
            .unwrap();
        assert!((solution[out - 1] - 1.101001).abs() < 1e-8, "{solution:?}");
    }
}
