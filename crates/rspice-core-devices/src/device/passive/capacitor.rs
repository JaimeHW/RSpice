//! Capacitor device model

use crate::config::ExpressionDialect;
use crate::device::behavioral::{
    BehavioralEnvironment, DerivativeTarget, KernelPrograms, compiled_expression_branch_partial,
    compiled_expression_node_partial, compiled_partial,
};
use crate::device::traits::{DynamicDevice, MatrixStamper};
use crate::expr::{
    CompiledExpr, Context, Expr, Linearized, LogarithmDomain, Vm, compile_shared,
    parse_expression_strict, resolve_file_lookup_functions_with_limits,
};
use crate::{NodeId, Value};
use std::path::Path;
use std::sync::Arc;

mod periodic;

const DERIVATIVE_REL_STEP: Value = 1.0e-6;
const DERIVATIVE_ABS_STEP: Value = 1.0e-9;

/// Value and Jacobian entries produced by a solution-dependent capacitor
/// expression at one trial solution.
#[derive(Debug, Clone, PartialEq)]
pub struct SolutionDependentCapacitorLinearization {
    /// Evaluated capacitance expression value.
    pub value: Value,
    /// `(global_solution_index, dC/dx)` entries for bound node voltages and
    /// branch currents referenced by the expression.
    pub partials: Vec<(usize, Value)>,
}

/// Compiled evaluator for a solution-dependent capacitor value expression.
///
/// Xyce permits the explicit capacitance (`C=`/`VALUE=`) of a capacitor to be
/// a behavioral expression involving circuit state, for example
/// `C={1p+V(ctrl)}`.  The ordinary [`Capacitor`] model intentionally remains a
/// compact numeric companion-model device; this evaluator owns only the
/// expression program and its bindings so the circuit storage can retain the
/// expression until a later stamping phase evaluates it.
///
/// The evaluator follows the same expression VM and reference-binding rules
/// as behavioral sources.  It does not stamp a device or apply capacitor
/// validity/temperature/multiplicity policy; those decisions belong to the
/// circuit builder and transient integrator.
#[derive(Debug, Clone)]
pub struct SolutionDependentCapacitor {
    /// Capacitor instance name, used to provide contextual binding errors.
    pub name: String,
    /// Original behavioral value expression for diagnostics and introspection.
    pub expression: String,
    /// Compiled expression program.
    pub program: CompiledExpr,
    /// Parsed expression used by the shared analytic derivative evaluator.
    ast: Arc<Expr>,
    integral_equations: Option<crate::device::behavioral::integrals::IntegralEquations>,
    vm: Vm,
    node_bindings: Vec<Option<usize>>,
    branch_bindings: Vec<Option<usize>>,
    node_values: Vec<Value>,
    branch_values: Vec<Value>,
    /// The partials a compiled kernel writes, by the expression's own node
    /// and branch index.
    node_partials: Vec<Value>,
    branch_partials: Vec<Value>,
    temperature: Value,
    frequency: Value,
    gmin: Value,
    expression_dialect: ExpressionDialect,
}

impl SolutionDependentCapacitor {
    #[doc(hidden)]
    pub fn dynamic_state_descriptor_gap(&self) -> Option<&'static str> {
        crate::device::behavioral::expression_descriptor_gap(
            &self.ast,
            self.program.sdt_count,
            true,
        )
    }

    /// Compile a solution-dependent capacitor value expression.
    pub fn new(name: String, expression: &str) -> Result<Self, String> {
        Self::new_with_source_path_and_limits(
            name,
            expression,
            None,
            crate::resource::ResourceLimits::default(),
        )
    }

    /// Compile an expression with deck-relative file-function support.
    pub fn new_with_source_path(
        name: String,
        expression: &str,
        source_path: Option<&Path>,
    ) -> Result<Self, String> {
        Self::new_with_source_path_and_limits(
            name,
            expression,
            source_path,
            crate::resource::ResourceLimits::default(),
        )
    }

    /// Compile an expression with an explicit resource policy for file-backed
    /// lookup functions.
    pub fn new_with_source_path_and_limits(
        name: String,
        expression: &str,
        source_path: Option<&Path>,
        resource_limits: crate::resource::ResourceLimits,
    ) -> Result<Self, String> {
        let ast = parse_expression_strict(expression).map_err(|error| {
            format!(
                "Invalid capacitor value expression '{}': {}",
                expression, error
            )
        })?;
        let ast = resolve_file_lookup_functions_with_limits(ast, source_path, resource_limits)
            .map_err(|error| {
                format!(
                    "Invalid capacitor value expression '{}': {}",
                    expression, error
                )
            })?;
        // The program keeps its tree, so the circuit builder can compile it.
        let ast = Arc::new(ast);
        let program = compile_shared(&ast);
        if !program.phases.is_empty() {
            return Err(format!(
                "Invalid capacitor value expression '{expression}': a capacitance cannot read \
                 idtmod(); compute the phase in a behavioral source and read its node"
            ));
        }
        let integral_equations =
            crate::device::behavioral::integrals::IntegralEquations::new(&ast, &program);

        Ok(Self {
            name,
            expression: expression.to_string(),
            program,
            integral_equations,
            ast,
            vm: Vm::new(),
            node_bindings: Vec::new(),
            branch_bindings: Vec::new(),
            node_values: Vec::new(),
            branch_values: Vec::new(),
            node_partials: Vec::new(),
            branch_partials: Vec::new(),
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            frequency: 0.0,
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
        })
    }

    /// Resolve V(...) and I(...) references against circuit solution indices.
    pub fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), String>
    where
        FN: Fn(&str) -> Option<usize>,
        FB: Fn(&str) -> Option<usize>,
    {
        self.node_bindings = vec![None; self.program.node_map.len()];
        for (name, &local_idx) in &self.program.node_map {
            let resolved = if crate::naming::is_spice_ground_name(name) {
                Some(0usize)
            } else {
                resolve_node(name)
            }
            .ok_or_else(|| {
                format!(
                    "Solution-dependent capacitor '{}' references unknown node '{}'",
                    self.name, name
                )
            })?;
            self.node_bindings[local_idx] = resolved.checked_sub(1);
        }

        self.branch_bindings = vec![None; self.program.branch_map.len()];
        for (name, &local_idx) in &self.program.branch_map {
            let resolved = resolve_branch(name).ok_or_else(|| {
                format!(
                    "Solution-dependent capacitor '{}' references unknown branch source '{}'",
                    self.name, name
                )
            })?;
            self.branch_bindings[local_idx] = Some(resolved);
        }

        self.node_values.resize(self.node_bindings.len(), 0.0);
        self.branch_values.resize(self.branch_bindings.len(), 0.0);
        self.node_partials.resize(self.node_bindings.len(), 0.0);
        self.branch_partials.resize(self.branch_bindings.len(), 0.0);
        Ok(())
    }

    /// What the circuit builder compiles of this capacitor: its value
    /// expression, and its integrals' equations.
    #[doc(hidden)]
    pub fn kernel_programs(&mut self) -> KernelPrograms<'_, CompiledExpr> {
        KernelPrograms {
            name: &self.name,
            dialect: self.expression_dialect,
            // The value comes from the VM without opting into IEEE.
            domain: LogarithmDomain::Guarded,
            program: &mut self.program,
            equations: self
                .integral_equations
                .iter_mut()
                .flat_map(|equations| equations.programs_mut())
                .collect(),
        }
    }

    #[inline]
    fn refresh_expression_inputs(&mut self, solution: &[Value]) {
        for (index, binding) in self.node_bindings.iter().enumerate() {
            self.node_values[index] = binding
                .and_then(|global_index| solution.get(global_index).copied())
                .unwrap_or(0.0);
        }
        for (index, binding) in self.branch_bindings.iter().enumerate() {
            self.branch_values[index] = binding
                .and_then(|global_index| solution.get(global_index).copied())
                .unwrap_or(0.0);
        }
    }

    /// Evaluate the capacitance expression against the current circuit state.
    pub fn evaluate(&mut self, solution: &[Value], time: Value) -> Value {
        self.refresh_expression_inputs(solution);
        self.evaluate_with_cached_inputs(time)
    }

    #[inline]
    fn evaluate_with_cached_inputs(&mut self, time: Value) -> Value {
        let context = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect);
        self.vm.execute(&self.program, &context)
    }

    /// [`Self::evaluate_with_cached_inputs`] and every input's partial from
    /// the compiled kernel in one call, into `node_partials` and
    /// `branch_partials`, when the expression reads the solution and a
    /// kernel is installed; `None`, having evaluated nothing, otherwise.
    fn linearize_compiled(&mut self, time: Value) -> Option<Linearized> {
        if self.program.kernel().is_none()
            || self
                .node_bindings
                .iter()
                .chain(&self.branch_bindings)
                .all(Option::is_none)
        {
            return None;
        }
        let context = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect);
        self.vm.execute_linearized(
            &self.program,
            &context,
            &mut self.node_partials,
            &mut self.branch_partials,
        )
    }

    #[inline]
    fn derivative_step(base: Value) -> Value {
        DERIVATIVE_ABS_STEP + DERIVATIVE_REL_STEP * base.abs().max(1.0)
    }

    fn estimate_node_partial(&mut self, index: usize, f0: Value, time: Value) -> Value {
        let base = self.node_values[index];
        let step = Self::derivative_step(base);
        self.node_values[index] = base + step;
        let plus = self.evaluate_with_cached_inputs(time);
        self.node_values[index] = base - step;
        let minus = self.evaluate_with_cached_inputs(time);
        self.node_values[index] = base;

        let derivative = if plus.is_finite() && minus.is_finite() {
            (plus - minus) / (2.0 * step)
        } else if plus.is_finite() && f0.is_finite() {
            (plus - f0) / step
        } else if minus.is_finite() && f0.is_finite() {
            (f0 - minus) / step
        } else {
            0.0
        };
        if derivative.is_finite() {
            derivative
        } else {
            0.0
        }
    }

    fn estimate_branch_partial(&mut self, index: usize, f0: Value, time: Value) -> Value {
        let base = self.branch_values[index];
        let step = Self::derivative_step(base);
        self.branch_values[index] = base + step;
        let plus = self.evaluate_with_cached_inputs(time);
        self.branch_values[index] = base - step;
        let minus = self.evaluate_with_cached_inputs(time);
        self.branch_values[index] = base;

        let derivative = if plus.is_finite() && minus.is_finite() {
            (plus - minus) / (2.0 * step)
        } else if plus.is_finite() && f0.is_finite() {
            (plus - f0) / step
        } else if minus.is_finite() && f0.is_finite() {
            (f0 - minus) / step
        } else {
            0.0
        };
        if derivative.is_finite() {
            derivative
        } else {
            0.0
        }
    }

    /// Evaluate and linearize the capacitance expression at a trial solution.
    ///
    /// Analytic derivatives share the behavioral-source expression evaluator.
    /// Expressions whose operators do not expose an analytic derivative use
    /// the same central finite-difference step and one-sided non-finite
    /// fallback as [`crate::device::BehavioralCurrentSource`].
    pub fn linearize(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> SolutionDependentCapacitorLinearization {
        self.refresh_expression_inputs(solution);
        let compiled = self.linearize_compiled(time);
        let value = match compiled {
            Some(linearized) => linearized.value,
            None => self.evaluate_with_cached_inputs(time),
        };
        let compiled = compiled.map(|linearized| linearized.partials);
        let mut partials =
            Vec::with_capacity(self.node_bindings.len() + self.branch_bindings.len());

        if !value.is_finite() {
            return SolutionDependentCapacitorLinearization { value, partials };
        }

        for index in 0..self.node_bindings.len() {
            let Some(global_index) = self.node_bindings[index] else {
                continue;
            };
            let derivative =
                compiled_partial(compiled, self.node_partials[index], self.expression_dialect)
                    .unwrap_or_else(|| {
                        compiled_expression_node_partial(
                            &self.ast,
                            &self.program,
                            &self.node_values,
                            &self.branch_values,
                            BehavioralEnvironment {
                                time,
                                frequency: self.frequency,
                                temperature: self.temperature,
                                gmin: self.gmin,
                                expression_dialect: self.expression_dialect,
                                // A behavioral capacitance's value comes from the VM
                                // without opting into IEEE, so its Jacobian keeps the
                                // same guard; the two must be one policy, not two.
                                logarithm_domain: LogarithmDomain::Guarded,
                            },
                            index,
                        )
                    })
                    .or_else(|| self.integral_partial(time, DerivativeTarget::Node(index)))
                    .unwrap_or_else(|| self.estimate_node_partial(index, value, time));
            partials.push((global_index, derivative));
        }

        for index in 0..self.branch_bindings.len() {
            let Some(global_index) = self.branch_bindings[index] else {
                continue;
            };
            let derivative = compiled_partial(
                compiled,
                self.branch_partials[index],
                self.expression_dialect,
            )
            .unwrap_or_else(|| {
                compiled_expression_branch_partial(
                    &self.ast,
                    &self.program,
                    &self.node_values,
                    &self.branch_values,
                    BehavioralEnvironment {
                        time,
                        frequency: self.frequency,
                        temperature: self.temperature,
                        gmin: self.gmin,
                        expression_dialect: self.expression_dialect,
                        // A behavioral capacitance's value comes from the VM
                        // without opting into IEEE, so its Jacobian keeps the
                        // same guard; the two must be one policy, not two.
                        logarithm_domain: LogarithmDomain::Guarded,
                    },
                    index,
                )
            })
            .or_else(|| self.integral_partial(time, DerivativeTarget::Branch(index)))
            .unwrap_or_else(|| self.estimate_branch_partial(index, value, time));
            partials.push((global_index, derivative));
        }

        SolutionDependentCapacitorLinearization { value, partials }
    }

    #[doc(hidden)]
    pub fn accepted_sdt_history(&self) -> Vec<crate::expr::AcceptedSdtState> {
        self.vm.accepted_sdt_history(self.program.sdt_count)
    }

    fn integral_partial(&self, time: Value, target: DerivativeTarget<'_>) -> Option<Value> {
        self.integral_equations.as_ref()?.transient_partial(
            &self.node_values,
            &self.branch_values,
            &self.accepted_sdt_history(),
            BehavioralEnvironment {
                time,
                frequency: self.frequency,
                temperature: self.temperature,
                gmin: self.gmin,
                expression_dialect: self.expression_dialect,
                logarithm_domain: LogarithmDomain::Guarded,
            },
            target,
        )
    }

    #[doc(hidden)]
    pub fn restore_sdt_history(&mut self, history: &[crate::expr::AcceptedSdtState]) {
        self.vm.restore_sdt_history(history);
    }

    /// Commit stateful expression operators after an accepted transient step.
    pub fn accept_transient_step(&mut self, solution: &[Value], time: Value) {
        let _ = self.evaluate(solution, time);
        self.vm.accept_transient_step(time);
    }

    /// Return the global solution indices referenced by this expression.
    pub fn bound_solution_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.node_bindings
            .iter()
            .chain(self.branch_bindings.iter())
            .filter_map(|binding| *binding)
    }

    /// Smooth prescribed C(t) has physical charge C(t)*V. Circuit-controlled
    /// and stateful capacitance laws need their own event coordinates.
    #[doc(hidden)]
    pub fn physical_time_program(&self) -> Option<(&CompiledExpr, Context<'_>)> {
        crate::device::behavioral::prepare_physical_time_program(
            &self.ast,
            (!self.is_solution_dependent() && self.program.sdt_count == 0).then(|| {
                (
                    &self.program,
                    self.periodicity_context().with_frequency(0.0),
                )
            }),
        )
    }

    /// Whether the expression reads a circuit node voltage or branch current.
    pub fn is_solution_dependent(&self) -> bool {
        !self.program.node_map.is_empty() || !self.program.branch_map.is_empty()
    }

    /// Set the circuit temperature (degrees Celsius) surfaced as `temper`.
    pub fn set_temperature(&mut self, temperature: Value) {
        self.temperature = temperature;
    }

    /// Set the active analysis frequency in hertz.
    pub fn set_frequency(&mut self, frequency: Value) {
        self.frequency = frequency;
    }

    /// Set the active nonlinear minimum conductance surfaced as `GMIN`.
    pub fn set_gmin(&mut self, gmin: Value) {
        self.gmin = gmin;
    }

    /// Set dialect-specific expression-function semantics.
    pub fn set_expression_dialect(&mut self, dialect: ExpressionDialect) {
        self.expression_dialect = dialect;
    }
}

/// Capacitor with companion model for transient analysis
#[derive(Debug, Clone)]
pub struct Capacitor {
    pub name: String,
    pub node_pos: NodeId,
    pub node_neg: NodeId,
    pub capacitance: Value,
    /// Voltage across capacitor at previous time step
    voltage_prev: Value,
    /// Accepted current from the positive terminal to the negative terminal.
    current_prev: Value,
}

impl Capacitor {
    pub fn new(name: String, node_pos: NodeId, node_neg: NodeId, capacitance: Value) -> Self {
        Self {
            name,
            node_pos,
            node_neg,
            capacitance,
            voltage_prev: 0.0,
            current_prev: 0.0,
        }
    }

    /// Get equivalent conductance for trapezoidal integration
    pub fn geq(&self, dt: Value) -> Value {
        2.0 * self.capacitance / dt
    }
}

impl DynamicDevice for Capacitor {
    fn stamp_transient(
        &self,
        _voltages: &[Value],
        dt: Value,
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        // i = (2C/dt) * (v - v_prev) - i_prev. A retry may have a
        // different dt, so form the source from the accepted state here.
        let geq = self.geq(dt);

        // Stamp conductance
        matrix.stamp(self.node_pos, self.node_pos, geq);
        matrix.stamp(self.node_pos, self.node_neg, -geq);
        matrix.stamp(self.node_neg, self.node_pos, -geq);
        matrix.stamp(self.node_neg, self.node_neg, geq);

        let history = geq * self.voltage_prev + self.current_prev;
        matrix.stamp_rhs(self.node_pos, history);
        matrix.stamp_rhs(self.node_neg, -history);
    }

    fn step(&mut self, voltages: &[Value], dt: Value) {
        let v_pos = if self.node_pos == 0 {
            0.0
        } else {
            voltages[self.node_pos - 1]
        };
        let v_neg = if self.node_neg == 0 {
            0.0
        } else {
            voltages[self.node_neg - 1]
        };
        let v = v_pos - v_neg;

        self.current_prev = self.geq(dt) * (v - self.voltage_prev) - self.current_prev;
        self.voltage_prev = v;
    }
}

#[cfg(test)]
mod solution_dependent_capacitor_tests {
    use super::*;

    #[test]
    fn capacitor_companion_preserves_current_across_retries_and_step_sizes() {
        #[derive(Default)]
        struct Rows([[Value; 3]; 3], [Value; 3]);
        impl MatrixStamper for Rows {
            fn stamp(&mut self, r: NodeId, c: NodeId, x: Value) {
                self.0[r][c] += x;
            }
            fn stamp_rhs(&mut self, r: NodeId, x: Value) {
                self.1[r] += x;
            }
        }
        // V(t) = t²/2 has a linear current, exact under trapezoidal integration.
        for sign in [1., -1.] {
            let mut c = Capacitor::new("C".into(), 1, 2, 1.);
            let mut t = 0.;
            for dt in [1., 1., 1., 0.25, 0.5] {
                t += dt;
                let v = [1. + sign * t * t / 2., 1.];
                c.stamp_transient(&v, dt * 2., &mut Rows::default(), &mut []);
                let mut stamp = Rows::default();
                c.stamp_transient(&v, dt, &mut stamp, &mut []);
                let current = |r: usize| stamp.0[r][1] * v[0] + stamp.0[r][2] * v[1] - stamp.1[r];
                assert_eq!(current(1), sign * t);
                assert_eq!(current(2), -sign * t);
                c.step(&v, dt);
            }
        }
    }

    #[test]
    fn binds_and_evaluates_voltage_and_branch_references() {
        let mut evaluator =
            SolutionDependentCapacitor::new("C1".to_string(), "1e-6 + V(ctrl) + I(V1)")
                .expect("solution-dependent capacitor expression parses");
        assert!(evaluator.is_solution_dependent());

        evaluator
            .bind_references(
                |name| (name.eq_ignore_ascii_case("ctrl")).then_some(1),
                |name| (name.eq_ignore_ascii_case("V1")).then_some(1),
            )
            .expect("solution-dependent capacitor references bind");

        let value = evaluator.evaluate(&[2.0, 3.0], 0.0);
        assert!((value - 5.000001).abs() < 1e-12, "evaluated value: {value}");
        let linearization = evaluator.linearize(&[2.0, 3.0], 0.0);
        assert!((linearization.value - value).abs() < 1e-12);
        assert_eq!(linearization.partials, vec![(0, 1.0), (1, 1.0)]);
        let mut bound = evaluator.bound_solution_indices().collect::<Vec<_>>();
        bound.sort_unstable();
        assert_eq!(bound, vec![0, 1]);
    }

    #[test]
    fn stateful_operator_uses_finite_difference_derivative_fallback() {
        let mut evaluator = SolutionDependentCapacitor::new("C1".to_string(), "sdt(V(ctrl))")
            .expect("stateful capacitor expression parses");
        evaluator
            .bind_references(
                |name| (name.eq_ignore_ascii_case("ctrl")).then_some(1),
                |_| None,
            )
            .expect("stateful capacitor reference binds");
        assert_eq!(evaluator.evaluate(&[2.0], 0.0), 0.0);
        evaluator.accept_transient_step(&[2.0], 0.0);

        let linearization = evaluator.linearize(&[4.0], 1.0);
        assert!((linearization.value - 3.0).abs() < 1e-12);
        assert_eq!(linearization.partials.len(), 1);
        assert!((linearization.partials[0].1 - 0.5).abs() < 1e-7);
    }

    #[test]
    fn reports_unknown_references_with_capacitor_context() {
        let mut evaluator = SolutionDependentCapacitor::new("Cbad".to_string(), "V(missing)")
            .expect("solution-dependent capacitor expression parses");
        let error = evaluator
            .bind_references(|_| None, |_| None)
            .expect_err("unknown capacitor probe must be rejected");
        assert!(error.contains("Cbad"), "error: {error}");
        assert!(error.contains("missing"), "error: {error}");
    }
}
