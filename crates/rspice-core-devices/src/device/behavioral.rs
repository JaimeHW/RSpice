//! Behavioral sources (B-elements)
//!
//! Implements voltage and current sources defined by arbitrary expressions.
//! Expressions are compiled to bytecode during circuit build for efficient
//! evaluation in the Newton-Raphson loop.

use crate::Value;
use crate::config::ExpressionDialect;
use crate::expr::Derivative;
use crate::expr::behavioral_derivative::{
    BehavioralDerivativeContext, eval_behavioral_expr_with_derivative,
    eval_behavioral_expr_with_derivative_at_boundary,
};
pub(crate) use crate::expr::behavioral_derivative::{
    BehavioralEnvironment, DerivativeTarget, compiled_expression_node_direction,
    eval_binary_with_derivative,
};
use crate::expr::{
    BinaryOp, CompiledExpr, Context, EXPR_ZERO_TOLERANCE, Expr, Function, Instruction, Linearized,
    LogarithmDomain, Partials, UnaryOp, Vm, compile, compile_shared, normalize_expression_boundary,
    parse_expression_strict, resolve_file_lookup_functions_with_limits,
};
use crate::solver::StaticMatrix;
use rspice_veriloga_runtime::spice_expr::rounding_bound_inflation;
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;

/// What the circuit builder compiles of an expression's owner: the program
/// its solves evaluate, for its value and every partial, and the equations
/// of its integrals, which they differentiate along a direction. All of
/// them evaluate in the owner's dialect and logarithm domain.
#[doc(hidden)]
pub struct KernelPrograms<'a, P> {
    pub name: &'a str,
    pub dialect: ExpressionDialect,
    pub domain: LogarithmDomain,
    pub program: &'a mut P,
    pub equations: Vec<&'a mut CompiledExpr>,
}

#[doc(hidden)]
pub mod breakpoints;
mod dc_controls;
#[doc(hidden)]
pub use dc_controls::DcControl;
use dc_controls::{Projection, correction_value};
mod history;
#[doc(hidden)]
pub mod integrals;
mod partials;
mod physical;
#[doc(hidden)]
pub use history::BehavioralAcceptedState;
#[doc(hidden)]
pub use integrals::{BehavioralFqPoint, BehavioralPhase};
#[doc(hidden)]
pub use physical::PhysicalSample;
pub(crate) use physical::prepared as prepare_physical_time_program;
pub(crate) mod periodicity;
mod quasi_periodic;
#[doc(hidden)]
pub use quasi_periodic::QuasiPeriodicClockBasis;
mod resolution;
#[doc(hidden)]
pub use breakpoints::BehavioralBreakpointError;
#[cfg(test)]
use breakpoints::expression_transient_breakpoints;

const DERIVATIVE_REL_STEP: Value = 1e-6;
const DERIVATIVE_ABS_STEP: Value = 1e-9;

fn finite_difference_with_one_sided_fallback(
    f0: Value,
    fp: Value,
    fm: Value,
    step: Value,
) -> Option<Value> {
    let central = (fp.is_finite() && fm.is_finite())
        .then(|| (fp - fm) / (2.0 * step))
        .filter(|derivative| derivative.is_finite());
    let forward = (fp.is_finite() && f0.is_finite())
        .then(|| (fp - f0) / step)
        .filter(|derivative| derivative.is_finite());
    let backward = (fm.is_finite() && f0.is_finite())
        .then(|| (f0 - fm) / step)
        .filter(|derivative| derivative.is_finite());
    central.or(forward).or(backward)
}

/// Result of resolving an `I(device)` operand in a behavioral expression.
///
/// A device can exist without owning an MNA branch-current solution variable.
/// Keeping that state distinct from an absent device prevents invalid lead
/// currents from being misreported as misspelled instance names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehavioralBranchResolution {
    Branch(usize),
    DeviceWithoutBranch,
    MissingDevice,
}

/// Stable reason why a behavioral expression reference could not be bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehavioralReferenceReason {
    LeadCurrentNotSolutionVariable,
    UnknownDevice,
    UnknownNode,
}

impl BehavioralReferenceReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LeadCurrentNotSolutionVariable => "lead_current_not_solution_variable",
            Self::UnknownDevice => "unknown_device",
            Self::UnknownNode => "unknown_node",
        }
    }
}

impl std::fmt::Display for BehavioralReferenceReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A node or `I(device)` operand in a behavioral expression could not be bound.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{}Device instance {canonical_owner_name}: Problem with value for {canonical_dependency_name} in {canonical_owner_name} ({reason})",
    .card.as_ref().map_or_else(String::new, |card| format!("{card}: "))
)]
pub struct BehavioralReferenceError {
    /// The file and line of the source's card, where a build knows it.
    pub card: Option<Box<rspice_core_base::source_location::NetlistSourceLocation>>,
    pub owner_name: String,
    pub canonical_owner_name: String,
    pub dependency_name: String,
    pub canonical_dependency_name: String,
    pub reason: BehavioralReferenceReason,
}

/// A behavioral source could not be evaluated or stamped without losing a
/// finite physical value.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum BehavioralEvaluationError {
    #[error(
        "behavioral {source_kind} source '{source_name}' produced non-finite {quantity} at time {time:.17e} s and frequency {frequency:.17e} Hz: {value}"
    )]
    NonFinite {
        source_kind: &'static str,
        source_name: String,
        quantity: String,
        time: Value,
        frequency: Value,
        value: Value,
    },
    #[error(
        "behavioral {source_kind} source '{source_name}' stamp failed at time {time:.17e} s and frequency {frequency:.17e} Hz: {detail}"
    )]
    Stamp {
        source_kind: &'static str,
        source_name: String,
        time: Value,
        frequency: Value,
        detail: String,
    },
}

/// One matrix entry a behavioral source contributes: where it lands and how
/// much it adds.
#[derive(Clone, Copy)]
struct BehavioralMatrixEntry {
    row: usize,
    column: usize,
    coefficient: Value,
}

fn try_stamp_behavioral_matrix_coefficient(
    matrix: &mut StaticMatrix,
    entry: BehavioralMatrixEntry,
    source_kind: &'static str,
    source_name: &str,
    time: Value,
    frequency: Value,
) -> Result<(), BehavioralEvaluationError> {
    let BehavioralMatrixEntry {
        row,
        column,
        coefficient,
    } = entry;
    matrix
        .try_add(row, column, coefficient)
        .map_err(|error| BehavioralEvaluationError::Stamp {
            source_kind,
            source_name: source_name.to_string(),
            time,
            frequency,
            detail: format!(
                "matrix coefficient {coefficient} at row {row}, column {column}: {error}"
            ),
        })
}

impl BehavioralReferenceError {
    fn new(owner_name: &str, dependency_name: &str, reason: BehavioralReferenceReason) -> Self {
        Self {
            card: None,
            owner_name: owner_name.to_string(),
            canonical_owner_name: owner_name.to_ascii_uppercase(),
            dependency_name: dependency_name.to_string(),
            canonical_dependency_name: dependency_name.to_ascii_uppercase(),
            reason,
        }
    }
}

/// Compiled behavioral voltage source
#[derive(Debug)]
pub struct BehavioralVoltageSource {
    /// Device name
    pub name: String,
    /// Positive node
    pub node_pos: usize,
    /// Negative node  
    pub node_neg: usize,
    /// Branch ordinal for MNA (1-based, converted to matrix index at stamp time)
    pub branch_ordinal: usize,
    /// Parsed expression used for structural analysis such as breakpoint extraction.
    ///
    /// Shared, as is `program`: neither changes after the source is built,
    /// and every rollback image of the device family clones the source.
    ast: Arc<Expr>,
    /// Compiled expression
    pub program: Arc<CompiledExpr>,
    /// Explicit accepted integral coordinates and their input equations.
    integral_equations: Option<integrals::IntegralEquations>,
    /// What a small-signal analysis sees of them; see
    /// [`Self::visit_small_signal_partials`].
    integral_small_signal: Option<integrals::IntegralSmallSignal>,
    /// VM for evaluation
    vm: Vm,
    /// Compiled-expression node references mapped to circuit solution indices
    node_bindings: Vec<Option<usize>>,
    /// Compiled-expression branch references mapped to circuit solution indices
    branch_bindings: Vec<Option<usize>>,
    /// Reused scratch storage for expression node values
    node_values: Vec<Value>,
    /// Reused scratch storage for expression branch-current values
    branch_values: Vec<Value>,
    /// Linearization partials d(expr)/d(node_values`[idx]`)
    node_partials: Vec<Value>,
    /// Linearization partials d(expr)/d(branch_values`[idx]`)
    branch_partials: Vec<Value>,
    /// Affine term for the most recent expression linearization.
    linearized_affine: Value,
    dc_inputs: Option<Arc<Projection>>,
    /// The expression value the most recent finite linearization formed
    /// that affine term from.
    linearized_value: Value,
    /// The latest stamp's record, then the one before it.
    stamps: [StampRecord; 2],
    /// Exact expression value and analysis time from the latest finite linearization.
    ///
    /// Transient correction-form solves may reconstruct an ideal voltage as
    /// `predictor + (target - predictor)`, losing low bits to cancellation.
    /// Retaining the expression result lets the circuit re-project a
    /// solution-independent voltage source without evaluating its VM twice.
    cached_exact_constraint: Option<(Value, Value)>,
    /// Circuit temperature in degrees Celsius, surfaced as `temper`.
    temperature: Value,
    /// Active analysis frequency in hertz.
    frequency: Value,
    /// Whether the resolved expression contains the live AC frequency.
    frequency_dependent: bool,
    /// Active nonlinear minimum conductance, surfaced as `GMIN`.
    gmin: Value,
    /// Dialect-specific expression-function semantics.
    expression_dialect: ExpressionDialect,
    /// True when the expression can jump discontinuously as its inputs cross a predicate.
    transient_voltage_lte_excluded: bool,
    /// Partials of an expression that are constants. See [`ConstantPartials`].
    constant_partials: ConstantPartials,
    /// Every input's analytic partial in one pass; see `partials.rs`.
    analytic_partials: partials::AnalyticPartials,
    /// Whether the partials enter the Jacobian and the small-signal matrix;
    /// see [`Self::set_jacobian`].
    jacobian: bool,
}

/// Field by field, so that `clone_from` keeps the destination's name and
/// scratch buffers: the transient's rollback image of the behavioral family is
/// refreshed with `clone_from` at every attempted step, and a derived `Clone`
/// would reallocate all of them each time. Both bodies destructure, so a new
/// field cannot be left out of either.
impl Clone for BehavioralVoltageSource {
    fn clone(&self) -> Self {
        let Self {
            name,
            node_pos,
            node_neg,
            branch_ordinal,
            ast,
            program,
            integral_equations,
            integral_small_signal,
            vm,
            node_bindings,
            branch_bindings,
            node_values,
            branch_values,
            node_partials,
            branch_partials,
            linearized_affine,
            dc_inputs,
            linearized_value,
            stamps,
            cached_exact_constraint,
            temperature,
            frequency,
            frequency_dependent,
            gmin,
            expression_dialect,
            transient_voltage_lte_excluded,
            constant_partials,
            analytic_partials,
            jacobian,
        } = self;
        Self {
            name: name.clone(),
            node_pos: *node_pos,
            node_neg: *node_neg,
            branch_ordinal: *branch_ordinal,
            ast: Arc::clone(ast),
            program: Arc::clone(program),
            integral_equations: integral_equations.clone(),
            integral_small_signal: integral_small_signal.clone(),
            vm: vm.clone(),
            node_bindings: node_bindings.clone(),
            branch_bindings: branch_bindings.clone(),
            node_values: node_values.clone(),
            branch_values: branch_values.clone(),
            node_partials: node_partials.clone(),
            branch_partials: branch_partials.clone(),
            linearized_affine: *linearized_affine,
            dc_inputs: dc_inputs.clone(),
            linearized_value: *linearized_value,
            stamps: stamps.clone(),
            cached_exact_constraint: *cached_exact_constraint,
            temperature: *temperature,
            frequency: *frequency,
            frequency_dependent: *frequency_dependent,
            gmin: *gmin,
            expression_dialect: *expression_dialect,
            transient_voltage_lte_excluded: *transient_voltage_lte_excluded,
            constant_partials: constant_partials.clone(),
            analytic_partials: analytic_partials.clone(),
            jacobian: *jacobian,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            name,
            node_pos,
            node_neg,
            branch_ordinal,
            ast,
            program,
            integral_equations,
            integral_small_signal,
            vm,
            node_bindings,
            branch_bindings,
            node_values,
            branch_values,
            node_partials,
            branch_partials,
            linearized_affine,
            dc_inputs,
            linearized_value,
            stamps,
            cached_exact_constraint,
            temperature,
            frequency,
            frequency_dependent,
            gmin,
            expression_dialect,
            transient_voltage_lte_excluded,
            constant_partials,
            analytic_partials,
            jacobian,
        } = source;
        self.name.clone_from(name);
        self.node_pos = *node_pos;
        self.node_neg = *node_neg;
        self.branch_ordinal = *branch_ordinal;
        self.ast.clone_from(ast);
        self.program.clone_from(program);
        self.integral_equations.clone_from(integral_equations);
        self.integral_small_signal.clone_from(integral_small_signal);
        self.vm.clone_from(vm);
        self.node_bindings.clone_from(node_bindings);
        self.branch_bindings.clone_from(branch_bindings);
        self.node_values.clone_from(node_values);
        self.branch_values.clone_from(branch_values);
        self.node_partials.clone_from(node_partials);
        self.branch_partials.clone_from(branch_partials);
        self.linearized_affine = *linearized_affine;
        self.dc_inputs.clone_from(dc_inputs);
        self.linearized_value = *linearized_value;
        self.stamps.clone_from(stamps);
        self.cached_exact_constraint = *cached_exact_constraint;
        self.temperature = *temperature;
        self.frequency = *frequency;
        self.frequency_dependent = *frequency_dependent;
        self.gmin = *gmin;
        self.expression_dialect = *expression_dialect;
        self.transient_voltage_lte_excluded = *transient_voltage_lte_excluded;
        self.constant_partials.clone_from(constant_partials);
        self.analytic_partials.clone_from(analytic_partials);
        self.jacobian = *jacobian;
    }
}

impl BehavioralVoltageSource {
    #[doc(hidden)]
    pub fn explicit_time_derivative(&self, time: Value) -> Option<Value> {
        if self.is_solution_dependent() {
            return None;
        }
        let context = BehavioralDerivativeContext {
            program: &self.program,
            node_values: &[],
            branch_values: &[],
            time,
            frequency: self.frequency,
            temperature: self.temperature,
            gmin: self.gmin,
            expression_dialect: self.expression_dialect,
            // The VM call below opts into IEEE, and this derivative is
            // compared against that value: they must be the same evaluator.
            logarithm_domain: LogarithmDomain::Ieee,
            target: DerivativeTarget::Time,
        };
        let (outgoing, derivative) = eval_behavioral_expr_with_derivative(&self.ast, &context)?;
        let derivative = derivative.binary64();
        let point = Vm::new().execute(
            &self.program,
            &Context::transient(&[], &[], time)
                .with_temperature(self.temperature)
                .with_frequency(self.frequency)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect)
                .with_ieee_logarithm(),
        );
        // A one-sided expression branch may have a finite slope after a jump.
        // It is not a finite displacement current at the published value.
        let scale = point.abs().max(outgoing.abs());
        (derivative.is_finite()
            && point.is_finite()
            && outgoing.is_finite()
            && (point == outgoing || (point - outgoing).abs() <= 8.0 * Value::EPSILON * scale))
            .then_some(derivative)
    }

    fn nonfinite_error(
        &self,
        quantity: impl Into<String>,
        time: Value,
        value: Value,
    ) -> BehavioralEvaluationError {
        BehavioralEvaluationError::NonFinite {
            source_kind: "voltage",
            source_name: self.name.clone(),
            quantity: quantity.into(),
            time,
            frequency: self.frequency,
            value,
        }
    }

    fn stamp_error(&self, time: Value, detail: impl Into<String>) -> BehavioralEvaluationError {
        BehavioralEvaluationError::Stamp {
            source_kind: "voltage",
            source_name: self.name.clone(),
            time,
            frequency: self.frequency,
            detail: detail.into(),
        }
    }

    /// Create a new behavioral voltage source
    pub fn new(
        name: String,
        node_pos: usize,
        node_neg: usize,
        branch_ordinal: usize,
        expression: &str,
    ) -> Result<Self, String> {
        Self::new_with_source_path(name, node_pos, node_neg, branch_ordinal, expression, None)
    }

    /// Create a new behavioral voltage source with deck-relative file-function support.
    pub fn new_with_source_path(
        name: String,
        node_pos: usize,
        node_neg: usize,
        branch_ordinal: usize,
        expression: &str,
        source_path: Option<&Path>,
    ) -> Result<Self, String> {
        Self::new_with_source_path_and_limits(
            name,
            node_pos,
            node_neg,
            branch_ordinal,
            expression,
            source_path,
            crate::resource::ResourceLimits::default(),
        )
    }

    /// Create a behavioral voltage source with file lookups governed by an explicit policy.
    pub fn new_with_source_path_and_limits(
        name: String,
        node_pos: usize,
        node_neg: usize,
        branch_ordinal: usize,
        expression: &str,
        source_path: Option<&Path>,
        resource_limits: crate::resource::ResourceLimits,
    ) -> Result<Self, String> {
        let ast = parse_expression_strict(expression)
            .map_err(|e| format!("Invalid behavioral expression '{}': {}", expression, e))?;
        let ast = resolve_file_lookup_functions_with_limits(ast, source_path, resource_limits)
            .map_err(|e| format!("Invalid behavioral expression '{}': {}", expression, e))?;
        Ok(Self::from_expression(
            name,
            node_pos,
            node_neg,
            branch_ordinal,
            ast,
        ))
    }

    /// A behavioural voltage source whose value is `expression`, an
    /// expression tree built in code rather than parsed: a code model's
    /// translation, say, with its lookup tables already resolved.
    pub fn from_expression(
        name: String,
        node_pos: usize,
        node_neg: usize,
        branch_ordinal: usize,
        expression: Expr,
    ) -> Self {
        let transient_voltage_lte_excluded =
            expression_excludes_voltage_output_from_transient_lte(&expression);
        let frequency_dependent = expression_depends_on_frequency(&expression);
        let ast = Arc::new(expression);
        let program = compile_shared(&ast);
        let integral_equations = integrals::IntegralEquations::new(&ast, &program);

        Self {
            name,
            node_pos,
            node_neg,
            branch_ordinal,
            ast,
            program: Arc::new(program),
            integral_equations,
            integral_small_signal: None,
            vm: Vm::new(),
            node_bindings: Vec::new(),
            branch_bindings: Vec::new(),
            node_values: Vec::new(),
            branch_values: Vec::new(),
            node_partials: Vec::new(),
            branch_partials: Vec::new(),
            linearized_affine: 0.0,
            dc_inputs: None,
            linearized_value: 0.0,
            stamps: Default::default(),
            cached_exact_constraint: None,
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            frequency: 0.0,
            frequency_dependent,
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
            transient_voltage_lte_excluded,
            constant_partials: ConstantPartials::default(),
            analytic_partials: partials::AnalyticPartials::default(),
            jacobian: true,
        }
    }

    /// Resolve V(...) and I(...) references against circuit node/branch indices.
    pub fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), BehavioralReferenceError>
    where
        FN: Fn(&str) -> Option<usize>,
        FB: Fn(&str) -> BehavioralBranchResolution,
    {
        self.invalidate_cached_exact_constraint();
        self.dc_inputs = None;
        self.constant_partials = ConstantPartials::for_expression(&self.ast);
        self.node_bindings = vec![None; self.program.node_map.len()];
        for (name, &local_idx) in &self.program.node_map {
            let resolved = if crate::naming::is_spice_ground_name(name) {
                Some(0usize)
            } else {
                resolve_node(name)
            }
            .ok_or_else(|| {
                BehavioralReferenceError::new(
                    &self.name,
                    name,
                    BehavioralReferenceReason::UnknownNode,
                )
            })?;
            self.node_bindings[local_idx] = resolved.checked_sub(1);
        }

        self.branch_bindings = vec![None; self.program.branch_map.len()];
        for (name, &local_idx) in &self.program.branch_map {
            let resolved = match resolve_branch(name) {
                BehavioralBranchResolution::Branch(index) => index,
                BehavioralBranchResolution::DeviceWithoutBranch => {
                    return Err(BehavioralReferenceError::new(
                        &self.name,
                        name,
                        BehavioralReferenceReason::LeadCurrentNotSolutionVariable,
                    ));
                }
                BehavioralBranchResolution::MissingDevice => {
                    return Err(BehavioralReferenceError::new(
                        &self.name,
                        name,
                        BehavioralReferenceReason::UnknownDevice,
                    ));
                }
            };
            self.branch_bindings[local_idx] = Some(resolved);
        }

        self.node_values.resize(self.node_bindings.len(), 0.0);
        self.branch_values.resize(self.branch_bindings.len(), 0.0);
        self.node_partials.resize(self.node_bindings.len(), 0.0);
        self.branch_partials.resize(self.branch_bindings.len(), 0.0);
        Ok(())
    }

    #[inline]
    fn refresh_expression_inputs(&mut self, solution: &[Value]) {
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            self.node_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            self.branch_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
    }

    /// Evaluate the expression with current circuit solution.
    pub fn evaluate(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        self.refresh_expression_inputs(solution);
        let value = self.evaluate_with_cached_inputs(time);
        if !value.is_finite() {
            self.invalidate_cached_exact_constraint();
            return Err(self.nonfinite_error("expression value", time, value));
        }
        Ok(value)
    }

    /// Evaluate an owned VM candidate without changing accepted operator state.
    /// The compiled expression and binding tables remain shared with this source.
    fn prepare_transient_step(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Vm, BehavioralEvaluationError> {
        self.refresh_expression_inputs(solution);
        let context = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        let mut candidate = self.vm.clone();
        let value = candidate.execute(&self.program, &context);
        if !value.is_finite() {
            return Err(self.nonfinite_error("expression value", time, value));
        }
        candidate.accept_transient_step(time);
        Ok(candidate)
    }

    #[inline]
    #[doc(hidden)]
    pub fn bound_solution_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.node_bindings
            .iter()
            .chain(self.branch_bindings.iter())
            .filter_map(|binding| *binding)
    }

    #[inline]
    #[doc(hidden)]
    pub fn excludes_output_from_transient_voltage_lte(&self) -> bool {
        self.transient_voltage_lte_excluded
    }

    /// `smallsig()` in this source's expression reads 1 from here on.
    pub(crate) fn enter_small_signal_analysis(&mut self) {
        if !self.program.small_signal_constants.is_empty() {
            Arc::make_mut(&mut self.program).enter_small_signal_analysis();
            self.dc_inputs = None;
        }
    }

    pub(crate) fn is_solution_dependent(&self) -> bool {
        !self.program.node_map.is_empty() || !self.program.branch_map.is_empty()
    }

    #[inline]
    fn invalidate_cached_exact_constraint(&mut self) {
        self.cached_exact_constraint = None;
    }

    /// Return the exact voltage constraint cached by a finite linearization at
    /// this exact transient time. Solution-dependent expressions remain Newton
    /// equations and must never be projected as prescribed voltages.
    #[doc(hidden)]
    pub fn cached_exact_constraint_at(&self, time: Value) -> Option<Value> {
        if self.is_solution_dependent() {
            return None;
        }
        self.cached_exact_constraint
            .filter(|(cached_time, _)| cached_time.to_bits() == time.to_bits())
            .map(|(_, value)| value)
    }

    /// Voltage observed by a completed stamp at this solution. This is
    /// readout only. A solution-dependent source is never a prescribed bias.
    #[doc(hidden)]
    pub fn observed_voltage_at(&self, solution: &[Value], time: Value) -> Option<Value> {
        let (cached_time, value) = self.cached_exact_constraint?;
        let stamp = &self.stamps[0];
        let matches = |bindings: &[Option<usize>], inputs: &[Value]| {
            bindings.len() == inputs.len()
                && bindings
                    .iter()
                    .zip(inputs)
                    .all(|(binding, value)| match binding {
                        Some(i) => solution
                            .get(*i)
                            .is_some_and(|actual| actual.to_bits() == value.to_bits()),
                        None => *value == 0.,
                    })
        };
        (cached_time.to_bits() == time.to_bits()
            && stamp.time.to_bits() == time.to_bits()
            && stamp.affine.is_some()
            && self.node_values == stamp.node_values
            && self.branch_values == stamp.branch_values
            && matches(&self.node_bindings, &stamp.node_values)
            && matches(&self.branch_bindings, &stamp.branch_values))
        .then_some(value)
    }

    #[inline]
    fn evaluate_with_cached_inputs(&mut self, time: Value) -> Value {
        let ctx = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        self.vm.execute(&self.program, &ctx)
    }

    /// [`Self::evaluate_with_cached_inputs`] and every input's partial from
    /// the compiled kernel in one call, into `node_partials` and
    /// `branch_partials`, when the linearization wants partials and a kernel
    /// is installed; `None`, having evaluated nothing, otherwise.
    fn linearize_compiled(&mut self, time: Value) -> Option<Linearized> {
        if !self.jacobian
            || self.constant_partials.get().is_some()
            || self.program.kernel().is_none()
        {
            return None;
        }
        let ctx = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        self.vm.execute_linearized(
            &self.program,
            &ctx,
            &mut self.node_partials,
            &mut self.branch_partials,
        )
    }

    /// The rounding, in units of the unit roundoff, of the values the two
    /// latest stamps put on this source's branch row: for each, the
    /// expression's running bound ([`Vm::rounding_bound`]) at the inputs and
    /// time it was evaluated at, plus the affine term's own arithmetic
    /// ([`affine_rounding`]); with how many instructions and further
    /// operations those took. `None` without a finite bound for both.
    #[doc(hidden)]
    pub fn stamp_rounding(&self) -> Option<StampRounding> {
        StampRecord::rounding(&self.stamps, &self.program, |record| {
            let ctx = Context::transient(&record.node_values, &record.branch_values, record.time)
                .with_frequency(self.frequency)
                .with_temperature(self.temperature)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect)
                .with_ieee_logarithm();
            self.vm.rounding_bound(&self.program, &ctx)
        })
    }

    /// Keep what the rounding of this stamp's values depends on, the stamp
    /// at `solution` and `time` whose linearization just finished, and the
    /// previous stamp's beside it.
    fn record_stamp(&mut self, solution: &[Value], time: Value) {
        let affine = affine_rounding(
            self.linearized_value,
            self.node_partials
                .iter()
                .zip(&self.node_bindings)
                .chain(self.branch_partials.iter().zip(&self.branch_bindings)),
            solution,
        );
        self.stamps.swap(0, 1);
        self.stamps[0].record(&self.node_values, &self.branch_values, time, affine);
    }

    /// Set the circuit temperature (degrees Celsius) surfaced as `temper`.
    pub fn set_temperature(&mut self, temperature: Value) {
        self.invalidate_cached_exact_constraint();
        self.temperature = temperature;
        self.refresh_moduli();
    }

    pub fn set_frequency(&mut self, frequency: Value) {
        self.invalidate_cached_exact_constraint();
        self.frequency = frequency;
    }

    /// Whether this source's resolved expression depends on `FREQ`/`HERTZ`.
    #[inline]
    #[doc(hidden)]
    pub fn is_frequency_dependent(&self) -> bool {
        self.frequency_dependent
    }

    #[doc(hidden)]
    pub fn dynamic_state_descriptor_gap(&self) -> Option<&'static str> {
        expression_descriptor_gap(
            &self.ast,
            self.program.sdt_count,
            self.is_solution_dependent(),
        )
    }

    pub fn set_gmin(&mut self, gmin: Value) {
        self.invalidate_cached_exact_constraint();
        self.gmin = gmin;
    }

    /// Leave the expression's partials out of every Jacobian and
    /// small-signal stamp, as LTspice's `NoJacob` does: the source still
    /// follows its inputs from one Newton iterate to the next, as a fixed
    /// point, and small-signal analyses see no response through it.
    #[doc(hidden)]
    pub fn set_jacobian(&mut self, jacobian: bool) {
        self.invalidate_cached_exact_constraint();
        self.jacobian = jacobian;
    }

    /// The dialect the expression is evaluated in.
    pub fn expression_dialect(&self) -> ExpressionDialect {
        self.expression_dialect
    }

    /// Set dialect-specific expression-function semantics.
    pub fn set_expression_dialect(&mut self, dialect: ExpressionDialect) {
        self.invalidate_cached_exact_constraint();
        self.constant_partials.forget();
        self.expression_dialect = dialect;
        self.refresh_moduli();
    }

    #[inline]
    fn derivative_step(base: Value) -> Value {
        DERIVATIVE_ABS_STEP + DERIVATIVE_REL_STEP * base.abs().max(1.0)
    }

    #[inline]
    fn estimate_node_partial(
        &mut self,
        idx: usize,
        f0: Value,
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        let base = self.node_values[idx];
        let h = Self::derivative_step(base);
        self.node_values[idx] = base + h;
        let fp = self.evaluate_with_cached_inputs(time);
        self.node_values[idx] = base - h;
        let fm = self.evaluate_with_cached_inputs(time);
        self.node_values[idx] = base;

        let df = finite_difference_with_one_sided_fallback(f0, fp, fm, h).ok_or_else(|| {
            self.nonfinite_error(
                format!("node derivative {idx} (no finite difference exists)"),
                time,
                Value::NAN,
            )
        })?;
        Ok(df)
    }

    #[inline]
    fn estimate_branch_partial(
        &mut self,
        idx: usize,
        f0: Value,
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        let base = self.branch_values[idx];
        let h = Self::derivative_step(base);
        self.branch_values[idx] = base + h;
        let fp = self.evaluate_with_cached_inputs(time);
        self.branch_values[idx] = base - h;
        let fm = self.evaluate_with_cached_inputs(time);
        self.branch_values[idx] = base;

        let df = finite_difference_with_one_sided_fallback(f0, fp, fm, h).ok_or_else(|| {
            self.nonfinite_error(
                format!("branch-current derivative {idx} (no finite difference exists)"),
                time,
                Value::NAN,
            )
        })?;
        Ok(df)
    }

    fn linearize_expression(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        self.invalidate_cached_exact_constraint();
        self.refresh_expression_inputs(solution);
        if let Some(plan) = self.dc_inputs.as_mut()
            && plan.active()
        {
            let context = Context::transient(&self.node_values, &self.branch_values, time)
                .with_frequency(self.frequency)
                .with_temperature(self.temperature)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect);
            let (value, affine) = Arc::make_mut(plan).linearize(
                context,
                self.jacobian,
                &mut self.node_partials,
                &mut self.branch_partials,
            )?;
            self.cached_exact_constraint = Some((time, value));
            self.linearized_affine = affine;
            self.linearized_value = value;
            return Ok(affine);
        }
        let compiled = self.linearize_compiled(time);
        if let Some(Linearized {
            value,
            partials: Partials::Computed,
        }) = compiled
            && !self.constant_partials.eligible
            && let Some(affine) = affine_of_compiled(
                value,
                [
                    (&self.node_bindings, &mut self.node_partials),
                    (&self.branch_bindings, &mut self.branch_partials),
                ],
                self.expression_dialect,
                solution,
            )
        {
            self.cached_exact_constraint = Some((time, value));
            self.linearized_affine = affine;
            self.linearized_value = value;
            return Ok(affine);
        }
        let f0 = match compiled {
            Some(linearized) => linearized.value,
            None => self.evaluate_with_cached_inputs(time),
        };

        if !f0.is_finite() {
            self.node_partials.fill(0.0);
            self.branch_partials.fill(0.0);
            self.linearized_affine = 0.0;
            self.linearized_value = 0.0;
            return Err(self.nonfinite_error("expression value", time, f0));
        }

        if !self.jacobian {
            self.node_partials.fill(0.0);
            self.branch_partials.fill(0.0);
        } else if let Some((node_partials, branch_partials)) = self.constant_partials.get() {
            self.node_partials.copy_from_slice(node_partials);
            self.branch_partials.copy_from_slice(branch_partials);
        } else {
            let environment = BehavioralEnvironment {
                time,
                frequency: self.frequency,
                temperature: self.temperature,
                gmin: self.gmin,
                expression_dialect: self.expression_dialect,
                logarithm_domain: LogarithmDomain::Ieee,
            };
            let compiled = compiled.map(|linearized| linearized.partials);
            if compiled.is_none() {
                self.analytic_partials.evaluate(
                    &self.ast,
                    &self.program,
                    &self.node_values,
                    &self.branch_values,
                    environment,
                );
            }
            let mut analytic_everywhere = true;
            for idx in 0..self.node_bindings.len() {
                self.node_partials[idx] = if self.node_bindings[idx].is_some() {
                    let analytic = compiled_partial(
                        compiled,
                        self.node_partials[idx],
                        self.expression_dialect,
                    )
                    .unwrap_or_else(|| {
                        self.analytic_partials.node(idx).unwrap_or_else(|| {
                            analytic_expression_partial(
                                &self.ast,
                                &self.program,
                                &self.node_values,
                                &self.branch_values,
                                environment,
                                DerivativeTarget::Node(idx),
                            )
                        })
                    });
                    analytic_everywhere &= analytic.is_some();
                    analytic
                        .or_else(|| self.integral_partial(time, DerivativeTarget::Node(idx)))
                        .map(Ok)
                        .unwrap_or_else(|| self.estimate_node_partial(idx, f0, time))?
                } else {
                    0.0
                };
            }
            for idx in 0..self.branch_bindings.len() {
                self.branch_partials[idx] = if self.branch_bindings[idx].is_some() {
                    let analytic = compiled_partial(
                        compiled,
                        self.branch_partials[idx],
                        self.expression_dialect,
                    )
                    .unwrap_or_else(|| {
                        self.analytic_partials.branch(idx).unwrap_or_else(|| {
                            analytic_expression_partial(
                                &self.ast,
                                &self.program,
                                &self.node_values,
                                &self.branch_values,
                                environment,
                                DerivativeTarget::Branch(idx),
                            )
                        })
                    });
                    analytic_everywhere &= analytic.is_some();
                    analytic
                        .or_else(|| self.integral_partial(time, DerivativeTarget::Branch(idx)))
                        .map(Ok)
                        .unwrap_or_else(|| self.estimate_branch_partial(idx, f0, time))?
                } else {
                    0.0
                };
            }
            self.constant_partials.retain(
                analytic_everywhere,
                (&self.node_bindings, &self.node_partials),
                (&self.branch_bindings, &self.branch_partials),
            );
        }

        let mut affine = f0;
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let term = self.node_partials[idx] * solution[*global_idx];
                if !term.is_finite() {
                    return Err(self.nonfinite_error(
                        format!("node affine product {idx}"),
                        time,
                        term,
                    ));
                }
                affine -= term;
                if !affine.is_finite() {
                    return Err(self.nonfinite_error("affine linearization", time, affine));
                }
            }
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let term = self.branch_partials[idx] * solution[*global_idx];
                if !term.is_finite() {
                    return Err(self.nonfinite_error(
                        format!("branch-current affine product {idx}"),
                        time,
                        term,
                    ));
                }
                affine -= term;
                if !affine.is_finite() {
                    return Err(self.nonfinite_error("affine linearization", time, affine));
                }
            }
        }
        self.cached_exact_constraint = Some((time, f0));
        self.linearized_affine = affine;
        self.linearized_value = f0;
        Ok(affine)
    }

    /// Refresh the linearization (value and partials) at the given
    /// operating point for small-signal assembly. AC has no time axis;
    /// expressions see t = 0.
    #[doc(hidden)]
    pub fn linearize_at(&mut self, solution: &[Value]) -> Result<(), BehavioralEvaluationError> {
        self.linearize_at_time(solution, 0.0)
    }

    /// Refresh the instantaneous value and partials on a periodic time grid.
    pub(crate) fn linearize_at_time(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.set_frequency(0.0);
        self.linearize_expression(solution, time)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn linearize_at_frequency(
        &mut self,
        solution: &[Value],
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        if !self.frequency_dependent {
            return Ok(());
        }
        self.set_frequency(frequency);
        self.linearize_expression(solution, 0.0)?;
        Ok(())
    }

    /// Linearize at an arbitrary state and frequency. Unlike
    /// [`Self::linearize_at_frequency`], this always refreshes the Jacobian
    /// because the supplied state may have changed.
    #[doc(hidden)]
    pub fn linearize_at_state_and_frequency(
        &mut self,
        solution: &[Value],
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.linearize_at_state_time_and_frequency(solution, 0.0, frequency)
    }

    /// Linearize at a state, an instant and a frequency: an expression of
    /// `time` takes its value at that instant, as on a periodic orbit. The
    /// integrals are held until [`Self::prepare_integral_small_signal`] lets
    /// them answer.
    #[doc(hidden)]
    pub fn linearize_at_state_time_and_frequency(
        &mut self,
        solution: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.set_frequency(frequency);
        self.linearize_expression(solution, time)?;
        self.integral_small_signal = None;
        Ok(())
    }

    /// Visit the cached linearized partials as `(solution_index, df/dx)`
    /// pairs. Valid after `linearize_at` (or any stamp call).
    #[doc(hidden)]
    pub fn linearized_partials(&self) -> impl Iterator<Item = (usize, Value)> + '_ {
        self.node_bindings
            .iter()
            .zip(&self.node_partials)
            .chain(self.branch_bindings.iter().zip(&self.branch_partials))
            .filter_map(|(binding, df)| binding.map(|idx| (idx, *df)))
    }

    fn linearized_expression_value(&self, solution: &[Value], stamped: bool) -> Value {
        let record = &self.stamps[0];
        let (nodes, branches) = if stamped && record.affine.is_some() {
            (&record.node_values, &record.branch_values)
        } else {
            (&self.node_values, &self.branch_values)
        };
        let change = tangent_change(solution, &self.node_bindings, &self.node_partials, nodes)
            + tangent_change(
                solution,
                &self.branch_bindings,
                &self.branch_partials,
                branches,
            );
        let predicted = self.linearized_value + change;
        if predicted.is_finite() {
            return predicted;
        }
        // A difference of opposite-sign finite inputs can overflow even
        // when the products in the affine form are representable.
        self.linearized_partials()
            .fold(self.linearized_affine, |sum, (i, df)| {
                sum + df * solution.get(i).copied().unwrap_or_default()
            })
    }

    fn linearization_converged(
        &mut self,
        solution: &[Value],
        time: Value,
        reltol: Value,
        abstol: Value,
    ) -> Result<bool, BehavioralEvaluationError> {
        let linearized = self.linearized_expression_value(solution, true);
        let actual = self.evaluate(solution, time)?;
        if !linearized.is_finite() {
            return Err(self.nonfinite_error("cached linearized value", time, linearized));
        }
        Ok(linearization_values_converged(
            actual, linearized, reltol, abstol,
        ))
    }

    /// Linearize at a transient iterate, as [`Self::stamp`] does: the value
    /// there into `value`, and the slopes into the next of `slopes`. The
    /// answer is [`Self::linearization_converged`]'s of the linearization
    /// before, by the relative and absolute tolerance of `judged`.
    fn follow(
        &mut self,
        solution: &[Value],
        time: Value,
        judged: Option<(Value, Value)>,
        value: &mut Value,
        slopes: &mut std::slice::IterMut<'_, Value>,
    ) -> Result<bool, BehavioralEvaluationError> {
        let foretold = judged.map(|_| self.linearized_expression_value(solution, false));
        if let Some(foretold) = foretold.filter(|foretold| !foretold.is_finite()) {
            return Err(self.nonfinite_error("cached linearized value", time, foretold));
        }
        self.linearize_expression(solution, time)?;
        *value = self.linearized_value;
        for ((_, partial), slope) in self.linearized_partials().zip(slopes) {
            *slope = partial;
        }
        Ok(judged
            .zip(foretold)
            .is_some_and(|((reltol, abstol), foretold)| {
                linearization_values_converged(*value, foretold, reltol, abstol)
            }))
    }

    /// Stamp into the matrix (MNA voltage source with computed value)
    pub fn stamp(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_voltage::<false>(matrix, rhs, solution, num_nodes, time)
    }

    fn stamp_voltage<const CORRECTION: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        let v_affine = self.linearize_expression(solution, time)?;
        self.record_stamp(solution, time);
        let br = num_nodes + self.branch_ordinal;
        let np = self.node_pos;
        let nn = self.node_neg;

        // Standard voltage source MNA stamping
        // Branch equation: V(n+) - V(n-) = v_value
        if np > 0 {
            try_stamp_behavioral_matrix_coefficient(
                matrix,
                BehavioralMatrixEntry {
                    row: br - 1,
                    column: np - 1,
                    coefficient: 1.0,
                },
                "voltage",
                &self.name,
                time,
                self.frequency,
            )?;
            try_stamp_behavioral_matrix_coefficient(
                matrix,
                BehavioralMatrixEntry {
                    row: np - 1,
                    column: br - 1,
                    coefficient: 1.0,
                },
                "voltage",
                &self.name,
                time,
                self.frequency,
            )?;
        }
        if nn > 0 {
            try_stamp_behavioral_matrix_coefficient(
                matrix,
                BehavioralMatrixEntry {
                    row: br - 1,
                    column: nn - 1,
                    coefficient: -1.0,
                },
                "voltage",
                &self.name,
                time,
                self.frequency,
            )?;
            try_stamp_behavioral_matrix_coefficient(
                matrix,
                BehavioralMatrixEntry {
                    row: nn - 1,
                    column: br - 1,
                    coefficient: -1.0,
                },
                "voltage",
                &self.name,
                time,
                self.frequency,
            )?;
        }

        // Linearized behavioral dependency terms on branch equation row:
        // V(np)-V(nn)-f(x) = 0 => row(br): ... + (-df/dx)*x = affine
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let df = self.node_partials[idx];
                if df != 0.0 {
                    try_stamp_behavioral_matrix_coefficient(
                        matrix,
                        BehavioralMatrixEntry {
                            row: br - 1,
                            column: *global_idx,
                            coefficient: -df,
                        },
                        "voltage",
                        &self.name,
                        time,
                        self.frequency,
                    )?;
                }
            }
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let df = self.branch_partials[idx];
                if df != 0.0 {
                    try_stamp_behavioral_matrix_coefficient(
                        matrix,
                        BehavioralMatrixEntry {
                            row: br - 1,
                            column: *global_idx,
                            coefficient: -df,
                        },
                        "voltage",
                        &self.name,
                        time,
                        self.frequency,
                    )?;
                }
            }
        }

        // RHS: branch equation
        let rhs_slot = rhs.get_mut(br - 1).ok_or_else(|| {
            self.stamp_error(
                time,
                format!("RHS row {} is outside the MNA system", br - 1),
            )
        })?;
        if CORRECTION {
            // The entire source was deferred until after b - A*x. Include
            // both its voltage constraint and its branch current in KCL.
            let at = |node: usize| {
                node.checked_sub(1)
                    .and_then(|row| solution.get(row).copied())
                    .unwrap_or_default()
            };
            *rhs_slot +=
                correction_value(&self.dc_inputs, self.linearized_value) - (at(np) - at(nn));
            if !rhs_slot.is_finite() {
                return Err(self.nonfinite_error("branch residual", time, *rhs_slot));
            }
            if np != nn {
                let current = at(br);
                for (node, term) in [(np, -current), (nn, current)] {
                    let Some(row) = node.checked_sub(1) else {
                        continue;
                    };
                    let slot = rhs.get_mut(row).ok_or_else(|| {
                        self.stamp_error(time, format!("RHS row {row} is outside the MNA system"))
                    })?;
                    *slot += term;
                    if !slot.is_finite() {
                        return Err(self.nonfinite_error("branch current residual", time, *slot));
                    }
                }
            }
        } else {
            *rhs_slot = v_affine;
        }
        Ok(())
    }
}

fn expression_excludes_voltage_output_from_transient_lte(expr: &Expr) -> bool {
    // Ideal voltage-source outputs are algebraic constraints. For source-imposed
    // time waveforms, breakpoint scheduling and connected dynamic states should
    // control accuracy; generic node-voltage LTE can otherwise collapse dt at
    // startup while chasing the source value itself.
    match expr {
        Expr::Const(_)
        | Expr::NodeVoltage(_)
        | Expr::BranchCurrent(_)
        | Expr::StringLiteral(_)
        | Expr::Frequency
        | Expr::Temperature
        | Expr::ThermalVoltage
        | Expr::Gmin => false,
        Expr::Time => true,
        Expr::LookupTable { input, table } => {
            table.transient_breakpoints
                && expression_excludes_voltage_output_from_transient_lte(input)
        }
        Expr::Unary { op, operand } => {
            matches!(op, UnaryOp::Not)
                || expression_excludes_voltage_output_from_transient_lte(operand)
        }
        Expr::Binary { op, left, right } => {
            matches!(
                op,
                BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge
                    | BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::And
                    | BinaryOp::Or
            ) || expression_excludes_voltage_output_from_transient_lte(left)
                || expression_excludes_voltage_output_from_transient_lte(right)
        }
        Expr::Function { func, args } => {
            matches!(
                func,
                Function::Trunc
                    | Function::Floor
                    | Function::Ceil
                    | Function::Round
                    | Function::Sign
                    | Function::HspiceSign
                    | Function::Stp
                    | Function::Ustep
                    | Function::Eq0
                    | Function::Ne0
                    | Function::Gt0
                    | Function::Lt0
                    | Function::Ge0
                    | Function::Le0
                    | Function::If
            ) || args
                .iter()
                .any(expression_excludes_voltage_output_from_transient_lte)
        }
    }
}

/// A frozen expression Jacobian is a descriptor only if its constitutive law
/// is autonomous and all private states have an explicit matrix coordinate.
/// Independent memoryless forcing does not enter the homogeneous operator.
pub(crate) fn expression_descriptor_gap(
    expr: &Expr,
    integral_count: usize,
    constitutive: bool,
) -> Option<&'static str> {
    if integral_count != 0 {
        Some("SDT integral state has no small-signal descriptor coordinate")
    } else if constitutive && expression_depends_on_frequency(expr) {
        Some("frequency-dependent constitutive expression has no qualified rational descriptor")
    } else if constitutive && !periodicity::memoryless_equation(expr) {
        Some("time-dependent constitutive expression has no autonomous descriptor")
    } else {
        None
    }
}

/// How an expression depends on the circuit unknowns (node voltages and
/// branch currents), for deciding whether its partials are constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnknownDependence {
    /// A number fixed when the source is built.
    Constant,
    /// Free of the unknowns, but moved by time, frequency, temperature, GMIN
    /// or a function's own state.
    Varying,
    /// Affine in the unknowns, every coefficient `Constant`.
    Affine,
    /// Anything else.
    Nonlinear,
}

fn unknown_dependence(expr: &Expr) -> UnknownDependence {
    use UnknownDependence::{Affine, Constant, Nonlinear, Varying};
    let free = |left: UnknownDependence, right: UnknownDependence| {
        if left == Constant && right == Constant {
            Constant
        } else {
            Varying
        }
    };
    match expr {
        Expr::Const(_) | Expr::StringLiteral(_) => Constant,
        Expr::Time | Expr::Frequency | Expr::Temperature | Expr::ThermalVoltage | Expr::Gmin => {
            Varying
        }
        Expr::NodeVoltage(_) | Expr::BranchCurrent(_) => Affine,
        Expr::Unary {
            op: UnaryOp::Neg,
            operand,
        } => unknown_dependence(operand),
        Expr::Unary {
            op: UnaryOp::Not,
            operand,
        } => match unknown_dependence(operand) {
            dependence @ (Constant | Varying) => dependence,
            Affine | Nonlinear => Nonlinear,
        },
        Expr::Binary { op, left, right } => {
            let (left, right) = (unknown_dependence(left), unknown_dependence(right));
            if left == Nonlinear || right == Nonlinear {
                return Nonlinear;
            }
            match op {
                BinaryOp::Add | BinaryOp::Sub if left == Affine || right == Affine => Affine,
                BinaryOp::Mul => match (left, right) {
                    (Affine, Constant) | (Constant, Affine) => Affine,
                    (Affine, _) | (_, Affine) => Nonlinear,
                    _ => free(left, right),
                },
                BinaryOp::Div => match (left, right) {
                    (Affine, Constant) => Affine,
                    (Affine, _) | (_, Affine) => Nonlinear,
                    _ => free(left, right),
                },
                _ if left == Affine || right == Affine => Nonlinear,
                _ => free(left, right),
            }
        }
        // A function can hold state or move with time even on constant
        // arguments, so it is never a constant coefficient.
        Expr::Function { args, .. } => {
            if args
                .iter()
                .all(|arg| matches!(unknown_dependence(arg), Constant | Varying))
            {
                Varying
            } else {
                Nonlinear
            }
        }
        Expr::LookupTable { input, .. } => match unknown_dependence(input) {
            Constant | Varying => Varying,
            Affine | Nonlinear => Nonlinear,
        },
    }
}

/// The partials of a behavioral expression, kept once they are known to be
/// constants.
///
/// Linearizing a source evaluates the analytic derivative once per referenced
/// node and branch, so an expression of `n` inputs costs `n` derivative passes
/// at every Newton iterate. When the expression is affine in the unknowns with
/// coefficients nothing at run time moves -- no input, time, frequency,
/// temperature or GMIN -- every partial is a constant: an unknown enters a
/// partial only through a product with a zero derivative, which adds a signed
/// zero to a non-zero result. Such partials are evaluated once, by the same
/// evaluator, and reused.
///
/// Only a fully analytic set with every bound partial finite and non-zero is
/// kept, so neither a finite-difference fallback nor the sign of a zero partial
/// is ever frozen. Binding the references again, which is also how a rewritten
/// expression is installed, or changing the dialect that normalizes the
/// derivative, discards it.
#[derive(Debug, Clone, Default)]
struct ConstantPartials {
    /// The expression qualifies; decided when its references are bound.
    eligible: bool,
    /// Node partials, then branch partials, once evaluated.
    values: Option<Arc<(Vec<Value>, Vec<Value>)>>,
}

impl ConstantPartials {
    fn for_expression(ast: &Expr) -> Self {
        Self {
            eligible: unknown_dependence(ast) == UnknownDependence::Affine,
            values: None,
        }
    }

    fn get(&self) -> Option<&(Vec<Value>, Vec<Value>)> {
        self.values.as_deref()
    }

    fn forget(&mut self) {
        self.values = None;
    }

    /// Keep a set the caller evaluated analytically everywhere, if it qualifies.
    fn retain(
        &mut self,
        analytic_everywhere: bool,
        (node_bindings, node_partials): (&[Option<usize>], &[Value]),
        (branch_bindings, branch_partials): (&[Option<usize>], &[Value]),
    ) {
        let usable = |bindings: &[Option<usize>], partials: &[Value]| {
            bindings.len() == partials.len()
                && bindings.iter().zip(partials).all(|(binding, partial)| {
                    binding.is_none() || (partial.is_finite() && *partial != 0.0)
                })
        };
        if self.eligible
            && analytic_everywhere
            && usable(node_bindings, node_partials)
            && usable(branch_bindings, branch_partials)
        {
            self.values = Some(Arc::new((node_partials.to_vec(), branch_partials.to_vec())));
        }
    }
}

/// Detect the live frequency after parameter/function expansion has produced
/// the canonical behavioral AST. Probe names remain ordinary strings in
/// `NodeVoltage`/`BranchCurrent`, so a node named `FREQ` is not misclassified.
pub(crate) fn expression_depends_on_frequency(expr: &Expr) -> bool {
    match expr {
        Expr::Frequency => true,
        Expr::Unary { operand, .. } => expression_depends_on_frequency(operand),
        Expr::Binary { left, right, .. } => {
            expression_depends_on_frequency(left) || expression_depends_on_frequency(right)
        }
        Expr::Function { args, .. } => args.iter().any(expression_depends_on_frequency),
        Expr::Const(_)
        | Expr::NodeVoltage(_)
        | Expr::BranchCurrent(_)
        | Expr::StringLiteral(_)
        | Expr::Time
        | Expr::Temperature
        | Expr::ThermalVoltage
        | Expr::Gmin => false,
        Expr::LookupTable { input, .. } => expression_depends_on_frequency(input),
    }
}

/// Normalize the partial of every bound reference, and take the products with
/// `solution` from the expression's `value`: what is left is the constant part
/// of its linearization. None where any of it is not finite, which the general
/// path then reports by name: a sum that once is not finite stays so.
#[inline]
fn affine_of_compiled(
    value: Value,
    references: [(&[Option<usize>], &mut [Value]); 2],
    dialect: ExpressionDialect,
    solution: &[Value],
) -> Option<Value> {
    let mut affine = value;
    for (bindings, partials) in references {
        for (binding, partial) in bindings.iter().zip(partials) {
            let Some(index) = *binding else {
                *partial = 0.0;
                continue;
            };
            *partial = normalize_expression_boundary(*partial, dialect);
            affine -= *partial * solution[index];
        }
    }
    affine.is_finite().then_some(affine)
}

/// The analytic partial a compiled kernel's `partials` give for an input
/// whose raw partial is `raw`, as [`analytic_expression_partial`] gives it:
/// `Some(answer)` when a kernel computed the partials (an abandoned one is
/// `Some(None)`), `None` when the caller must take the evaluator's.
#[inline]
pub(crate) fn compiled_partial(
    partials: Option<Partials>,
    raw: Value,
    dialect: ExpressionDialect,
) -> Option<Option<Value>> {
    match partials? {
        Partials::Computed => {
            let partial = normalize_expression_boundary(raw, dialect);
            Some(partial.is_finite().then_some(partial))
        }
        Partials::Abandoned => Some(None),
    }
}

fn analytic_expression_partial(
    expr: &Expr,
    program: &CompiledExpr,
    node_values: &[Value],
    branch_values: &[Value],
    environment: BehavioralEnvironment,
    target: DerivativeTarget<'_>,
) -> Option<Value> {
    let BehavioralEnvironment {
        time,
        frequency,
        temperature,
        gmin,
        expression_dialect,
        logarithm_domain,
    } = environment;
    let context = BehavioralDerivativeContext {
        program,
        node_values,
        branch_values,
        time,
        frequency,
        temperature,
        gmin,
        expression_dialect,
        logarithm_domain,
        target,
    };
    let (_, derivative) = eval_behavioral_expr_with_derivative_at_boundary(expr, &context)?;
    derivative.is_finite().then_some(derivative)
}

/// Evaluate the analytic derivative of a compiled behavioral expression with
/// respect to one expression-local node voltage. Passive behavioral-value
/// evaluators use this shared implementation so their Jacobian semantics stay
/// aligned with B-sources; callers provide a finite-difference fallback when
/// an expression operator has no analytic derivative.
pub(crate) fn compiled_expression_node_partial(
    expr: &Expr,
    program: &CompiledExpr,
    node_values: &[Value],
    branch_values: &[Value],
    environment: BehavioralEnvironment,
    node_index: usize,
) -> Option<Value> {
    analytic_expression_partial(
        expr,
        program,
        node_values,
        branch_values,
        environment,
        DerivativeTarget::Node(node_index),
    )
}

/// Evaluate the analytic derivative of a compiled behavioral expression with
/// respect to one expression-local branch current. See
/// [`compiled_expression_node_partial`] for the shared derivative contract.
pub(crate) fn compiled_expression_branch_partial(
    expr: &Expr,
    program: &CompiledExpr,
    node_values: &[Value],
    branch_values: &[Value],
    environment: BehavioralEnvironment,
    branch_index: usize,
) -> Option<Value> {
    analytic_expression_partial(
        expr,
        program,
        node_values,
        branch_values,
        environment,
        DerivativeTarget::Branch(branch_index),
    )
}

/// Evaluate the exact directional derivative of a real expression from
/// caller-supplied scalar leaves, including scoped user-defined functions.
///
/// Every entry in `derivative_targets` must be an alias for the same physical
/// scalar and therefore have the same numeric value in `parameters`. This is
/// the semantic primitive used by output-domain `DDX`: Xyce differentiates
/// the expression AST directly, so numerical differencing is neither precise
/// enough nor correct at branch points.
pub fn evaluate_parameter_directional_derivative(
    expression: &str,
    parameters: &crate::netlist::expr::ParamContext,
    derivative_targets: &[String],
) -> Result<Value, String> {
    let derivative_targets = derivative_targets
        .iter()
        .map(|target| target.to_ascii_uppercase())
        .collect::<std::collections::BTreeSet<_>>();
    let parsed =
        crate::netlist::expr::parse_expression(expression).map_err(|error| error.to_string())?;
    if derivative_targets.is_empty() {
        return Err("DDX has no derivative target".to_string());
    }
    let mut program = crate::netlist::expr::PreparedExpression::compile(&parsed, parameters)
        .map_err(|error| error.to_string())?;
    let representative = derivative_targets
        .iter()
        .next()
        .expect("non-empty target set");
    let real_target = |name: &str| {
        let value = parameters
            .get_complex(name)
            .ok_or_else(|| format!("DDX derivative target '{name}' has no numeric value"))?;
        if !crate::netlist::expr::is_real(value) {
            return Err(format!("DDX derivative target '{name}' is not real-valued"));
        }
        Ok(value.re)
    };
    let target_value = real_target(representative)?;
    for alias in derivative_targets.iter().skip(1) {
        if real_target(alias)?.to_bits() != target_value.to_bits() {
            return Err(format!(
                "DDX derivative aliases '{representative}' and '{alias}' have different values"
            ));
        }
    }
    let mut target_present = false;
    program.visit_runtime_parameters(|name| {
        target_present |= derivative_targets.contains(name);
    });
    if !target_present {
        return Err(format!(
            "directional output derivative target '{representative}' is absent from the expression"
        ));
    }
    let (_, derivative) = program
        .evaluate_scalar_direction_with(parameters, &mut |name| {
            Ok(derivative_targets
                .contains(name)
                .then_some((target_value.into(), 1.0.into())))
        })
        .map_err(|error| error.to_string())?;
    Ok(normalize_expression_boundary(
        derivative.binary64(),
        parameters.expression_dialect(),
    ))
}

/// Predict at x + dx as f(x) + J*dx. Reconstructing f(x) from the
/// intercept and J*x can drop a finite offset even when dx is zero.
#[inline]
fn tangent_change(
    solution: &[Value],
    bindings: &[Option<usize>],
    partials: &[Value],
    inputs: &[Value],
) -> Value {
    bindings
        .iter()
        .zip(partials)
        .zip(inputs)
        .filter_map(|((binding, df), previous)| {
            binding.and_then(|i| solution.get(i).map(|value| df * (value - previous)))
        })
        .sum()
}

fn linearization_values_converged(
    actual: Value,
    linearized: Value,
    reltol: Value,
    abstol: Value,
) -> bool {
    if !actual.is_finite() || !linearized.is_finite() {
        return false;
    }
    let scale = actual.abs().max(linearized.abs()).max(1.0);
    (actual - linearized).abs() <= abstol + reltol * scale
}

/// Compiled behavioral current source
#[derive(Debug)]
pub struct BehavioralCurrentSource {
    /// Device name
    pub name: String,
    /// Positive node (current flows into)
    pub node_pos: usize,
    /// Negative node (current flows out of)
    pub node_neg: usize,
    /// Parsed expression used for structural analysis such as breakpoint extraction.
    ///
    /// Shared, as is `program`: neither changes after the source is built,
    /// and every rollback image of the device family clones the source.
    ast: Arc<Expr>,
    /// Compiled expression
    pub program: Arc<CompiledExpr>,
    /// Explicit accepted integral coordinates and their input equations.
    integral_equations: Option<integrals::IntegralEquations>,
    /// What a small-signal analysis sees of them; see
    /// [`Self::visit_small_signal_partials`].
    integral_small_signal: Option<integrals::IntegralSmallSignal>,
    /// VM for evaluation
    vm: Vm,
    /// Compiled-expression node references mapped to circuit solution indices
    node_bindings: Vec<Option<usize>>,
    /// Compiled-expression branch references mapped to circuit solution indices
    branch_bindings: Vec<Option<usize>>,
    /// Reused scratch storage for expression node values
    node_values: Vec<Value>,
    /// Reused scratch storage for expression branch-current values
    branch_values: Vec<Value>,
    /// Linearization partials d(expr)/d(node_values`[idx]`)
    node_partials: Vec<Value>,
    /// Linearization partials d(expr)/d(branch_values`[idx]`)
    branch_partials: Vec<Value>,
    /// Affine term for the most recent expression linearization.
    linearized_affine: Value,
    dc_inputs: Option<Arc<Projection>>,
    /// The expression value the most recent finite linearization formed
    /// that affine term from.
    linearized_value: Value,
    /// The time of that linearization, while the inputs held are still its
    /// own and they and the time make the value alone.
    linearized_at: Option<Value>,
    /// The latest stamp's record, then the one before it.
    stamps: [StampRecord; 2],
    /// Circuit temperature in degrees Celsius, surfaced as `temper`.
    temperature: Value,
    /// Active analysis frequency in hertz.
    frequency: Value,
    /// Whether the resolved expression contains the live AC frequency.
    frequency_dependent: bool,
    /// Active nonlinear minimum conductance, surfaced as `GMIN`.
    gmin: Value,
    /// Dialect-specific expression-function semantics.
    expression_dialect: ExpressionDialect,
    /// Whether this expression represents a two-terminal device whose lead
    /// current and power are part of the public device-observable surface.
    two_terminal_observables: bool,
    /// Partials of an expression that are constants. See [`ConstantPartials`].
    constant_partials: ConstantPartials,
    /// Every input's analytic partial in one pass; see `partials.rs`.
    analytic_partials: partials::AnalyticPartials,
    /// Whether the partials enter the Jacobian and the small-signal matrix;
    /// see [`Self::set_jacobian`].
    jacobian: bool,
}

/// Field by field, for the reason given on [`BehavioralVoltageSource`]'s
/// `Clone`: the per-step rollback image is refreshed with `clone_from`.
impl Clone for BehavioralCurrentSource {
    fn clone(&self) -> Self {
        let Self {
            name,
            node_pos,
            node_neg,
            ast,
            program,
            integral_equations,
            integral_small_signal,
            vm,
            node_bindings,
            branch_bindings,
            node_values,
            branch_values,
            node_partials,
            branch_partials,
            linearized_affine,
            dc_inputs,
            linearized_value,
            linearized_at,
            stamps,
            temperature,
            frequency,
            frequency_dependent,
            gmin,
            expression_dialect,
            two_terminal_observables,
            constant_partials,
            analytic_partials,
            jacobian,
        } = self;
        Self {
            name: name.clone(),
            node_pos: *node_pos,
            node_neg: *node_neg,
            ast: Arc::clone(ast),
            program: Arc::clone(program),
            integral_equations: integral_equations.clone(),
            integral_small_signal: integral_small_signal.clone(),
            vm: vm.clone(),
            node_bindings: node_bindings.clone(),
            branch_bindings: branch_bindings.clone(),
            node_values: node_values.clone(),
            branch_values: branch_values.clone(),
            node_partials: node_partials.clone(),
            branch_partials: branch_partials.clone(),
            linearized_affine: *linearized_affine,
            dc_inputs: dc_inputs.clone(),
            linearized_value: *linearized_value,
            linearized_at: *linearized_at,
            stamps: stamps.clone(),
            temperature: *temperature,
            frequency: *frequency,
            frequency_dependent: *frequency_dependent,
            gmin: *gmin,
            expression_dialect: *expression_dialect,
            two_terminal_observables: *two_terminal_observables,
            constant_partials: constant_partials.clone(),
            analytic_partials: analytic_partials.clone(),
            jacobian: *jacobian,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            name,
            node_pos,
            node_neg,
            ast,
            program,
            integral_equations,
            integral_small_signal,
            vm,
            node_bindings,
            branch_bindings,
            node_values,
            branch_values,
            node_partials,
            branch_partials,
            linearized_affine,
            dc_inputs,
            linearized_value,
            linearized_at,
            stamps,
            temperature,
            frequency,
            frequency_dependent,
            gmin,
            expression_dialect,
            two_terminal_observables,
            constant_partials,
            analytic_partials,
            jacobian,
        } = source;
        self.name.clone_from(name);
        self.node_pos = *node_pos;
        self.node_neg = *node_neg;
        self.ast.clone_from(ast);
        self.program.clone_from(program);
        self.integral_equations.clone_from(integral_equations);
        self.integral_small_signal.clone_from(integral_small_signal);
        self.vm.clone_from(vm);
        self.node_bindings.clone_from(node_bindings);
        self.branch_bindings.clone_from(branch_bindings);
        self.node_values.clone_from(node_values);
        self.branch_values.clone_from(branch_values);
        self.node_partials.clone_from(node_partials);
        self.branch_partials.clone_from(branch_partials);
        self.linearized_affine = *linearized_affine;
        self.dc_inputs.clone_from(dc_inputs);
        self.linearized_value = *linearized_value;
        self.linearized_at = *linearized_at;
        self.stamps.clone_from(stamps);
        self.temperature = *temperature;
        self.frequency = *frequency;
        self.frequency_dependent = *frequency_dependent;
        self.gmin = *gmin;
        self.expression_dialect = *expression_dialect;
        self.two_terminal_observables = *two_terminal_observables;
        self.constant_partials.clone_from(constant_partials);
        self.analytic_partials.clone_from(analytic_partials);
        self.jacobian = *jacobian;
    }
}

impl BehavioralCurrentSource {
    fn nonfinite_error(
        &self,
        quantity: impl Into<String>,
        time: Value,
        value: Value,
    ) -> BehavioralEvaluationError {
        BehavioralEvaluationError::NonFinite {
            source_kind: "current",
            source_name: self.name.clone(),
            quantity: quantity.into(),
            time,
            frequency: self.frequency,
            value,
        }
    }

    fn stamp_error(&self, time: Value, detail: impl Into<String>) -> BehavioralEvaluationError {
        BehavioralEvaluationError::Stamp {
            source_kind: "current",
            source_name: self.name.clone(),
            time,
            frequency: self.frequency,
            detail: detail.into(),
        }
    }

    /// Create a new behavioral current source
    pub fn new(
        name: String,
        node_pos: usize,
        node_neg: usize,
        expression: &str,
    ) -> Result<Self, String> {
        Self::new_with_source_path(name, node_pos, node_neg, expression, None)
    }

    /// Create a new behavioral current source with deck-relative file-function support.
    pub fn new_with_source_path(
        name: String,
        node_pos: usize,
        node_neg: usize,
        expression: &str,
        source_path: Option<&Path>,
    ) -> Result<Self, String> {
        Self::new_with_source_path_and_limits(
            name,
            node_pos,
            node_neg,
            expression,
            source_path,
            crate::resource::ResourceLimits::default(),
        )
    }

    /// Create a behavioral current source with file lookups governed by an explicit policy.
    pub fn new_with_source_path_and_limits(
        name: String,
        node_pos: usize,
        node_neg: usize,
        expression: &str,
        source_path: Option<&Path>,
        resource_limits: crate::resource::ResourceLimits,
    ) -> Result<Self, String> {
        let ast = parse_expression_strict(expression)
            .map_err(|e| format!("Invalid behavioral expression '{}': {}", expression, e))?;
        let ast = resolve_file_lookup_functions_with_limits(ast, source_path, resource_limits)
            .map_err(|e| format!("Invalid behavioral expression '{}': {}", expression, e))?;
        Ok(Self::from_expression(name, node_pos, node_neg, ast))
    }

    /// A behavioural current source whose value is `expression`, an
    /// expression tree built in code rather than parsed: a code model's
    /// translation, say, with its lookup tables already resolved.
    pub fn from_expression(
        name: String,
        node_pos: usize,
        node_neg: usize,
        expression: Expr,
    ) -> Self {
        let frequency_dependent = expression_depends_on_frequency(&expression);
        let ast = Arc::new(expression);
        let program = compile_shared(&ast);
        let integral_equations = integrals::IntegralEquations::new(&ast, &program);

        Self {
            name,
            node_pos,
            node_neg,
            ast,
            program: Arc::new(program),
            integral_equations,
            integral_small_signal: None,
            vm: Vm::new(),
            node_bindings: Vec::new(),
            branch_bindings: Vec::new(),
            node_values: Vec::new(),
            branch_values: Vec::new(),
            node_partials: Vec::new(),
            branch_partials: Vec::new(),
            linearized_affine: 0.0,
            dc_inputs: None,
            linearized_value: 0.0,
            linearized_at: None,
            stamps: Default::default(),
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            frequency: 0.0,
            frequency_dependent,
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
            two_terminal_observables: false,
            constant_partials: ConstantPartials::default(),
            analytic_partials: partials::AnalyticPartials::default(),
            jacobian: true,
        }
    }

    /// Resolve V(...) and I(...) references against circuit node/branch indices.
    pub fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), BehavioralReferenceError>
    where
        FN: Fn(&str) -> Option<usize>,
        FB: Fn(&str) -> BehavioralBranchResolution,
    {
        self.dc_inputs = None;
        self.constant_partials = ConstantPartials::for_expression(&self.ast);
        self.node_bindings = vec![None; self.program.node_map.len()];
        for (name, &local_idx) in &self.program.node_map {
            let resolved = if crate::naming::is_spice_ground_name(name) {
                Some(0usize)
            } else {
                resolve_node(name)
            }
            .ok_or_else(|| {
                BehavioralReferenceError::new(
                    &self.name,
                    name,
                    BehavioralReferenceReason::UnknownNode,
                )
            })?;
            self.node_bindings[local_idx] = resolved.checked_sub(1);
        }

        self.branch_bindings = vec![None; self.program.branch_map.len()];
        for (name, &local_idx) in &self.program.branch_map {
            let resolved = match resolve_branch(name) {
                BehavioralBranchResolution::Branch(index) => index,
                BehavioralBranchResolution::DeviceWithoutBranch => {
                    return Err(BehavioralReferenceError::new(
                        &self.name,
                        name,
                        BehavioralReferenceReason::LeadCurrentNotSolutionVariable,
                    ));
                }
                BehavioralBranchResolution::MissingDevice => {
                    return Err(BehavioralReferenceError::new(
                        &self.name,
                        name,
                        BehavioralReferenceReason::UnknownDevice,
                    ));
                }
            };
            self.branch_bindings[local_idx] = Some(resolved);
        }

        self.node_values.resize(self.node_bindings.len(), 0.0);
        self.branch_values.resize(self.branch_bindings.len(), 0.0);
        self.node_partials.resize(self.node_bindings.len(), 0.0);
        self.branch_partials.resize(self.branch_bindings.len(), 0.0);
        Ok(())
    }

    #[inline]
    fn refresh_expression_inputs(&mut self, solution: &[Value]) {
        self.linearized_at = None;
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            self.node_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            self.branch_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
    }

    /// Whether the inputs held are those of `solution`.
    fn holds_inputs_of(&self, solution: &[Value]) -> bool {
        (self.node_bindings.iter().zip(&self.node_values))
            .chain(self.branch_bindings.iter().zip(&self.branch_values))
            .all(|(binding, held)| {
                let value = binding.and_then(|idx| solution.get(idx).copied());
                value.unwrap_or(0.0).to_bits() == held.to_bits()
            })
    }

    /// Evaluate the expression with current circuit solution, or answer with
    /// the value it was linearized at there.
    pub fn evaluate(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        if self.linearized_at == Some(time) && self.holds_inputs_of(solution) {
            return Ok(self.linearized_value);
        }
        self.refresh_expression_inputs(solution);
        let value = self.evaluate_with_cached_inputs(time);
        if !value.is_finite() {
            return Err(self.nonfinite_error("expression value", time, value));
        }
        Ok(value)
    }

    /// Evaluate an owned VM candidate without changing accepted operator state.
    /// The compiled expression and binding tables remain shared with this source.
    fn prepare_transient_step(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Vm, BehavioralEvaluationError> {
        self.refresh_expression_inputs(solution);
        let context = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        let mut candidate = self.vm.clone();
        let value = candidate.execute(&self.program, &context);
        if !value.is_finite() {
            return Err(self.nonfinite_error("expression value", time, value));
        }
        candidate.accept_transient_step(time);
        Ok(candidate)
    }

    #[inline]
    #[doc(hidden)]
    pub fn bound_solution_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.node_bindings
            .iter()
            .chain(self.branch_bindings.iter())
            .filter_map(|binding| *binding)
    }

    /// `smallsig()` in this source's expression reads 1 from here on.
    #[doc(hidden)]
    pub fn enter_small_signal_analysis(&mut self) {
        if !self.program.small_signal_constants.is_empty() {
            Arc::make_mut(&mut self.program).enter_small_signal_analysis();
            self.dc_inputs = None;
        }
    }

    pub(crate) fn is_solution_dependent(&self) -> bool {
        !self.program.node_map.is_empty() || !self.program.branch_map.is_empty()
    }

    #[inline]
    fn evaluate_with_cached_inputs(&mut self, time: Value) -> Value {
        let ctx = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        self.vm.execute(&self.program, &ctx)
    }

    /// [`Self::evaluate_with_cached_inputs`] and every input's partial from
    /// the compiled kernel in one call, into `node_partials` and
    /// `branch_partials`, when the linearization wants partials and a kernel
    /// is installed; `None`, having evaluated nothing, otherwise.
    fn linearize_compiled(&mut self, time: Value) -> Option<Linearized> {
        if !self.jacobian
            || self.constant_partials.get().is_some()
            || self.program.kernel().is_none()
        {
            return None;
        }
        let ctx = Context::transient(&self.node_values, &self.branch_values, time)
            .with_frequency(self.frequency)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect)
            .with_ieee_logarithm();
        self.vm.execute_linearized(
            &self.program,
            &ctx,
            &mut self.node_partials,
            &mut self.branch_partials,
        )
    }

    /// The rounding, in units of the unit roundoff, of the values the two
    /// latest stamps put on this source's two node rows: for each, the
    /// expression's running bound ([`Vm::rounding_bound`]) at the inputs and
    /// time it was evaluated at, plus the affine term's own arithmetic
    /// ([`affine_rounding`]); with how many instructions and further
    /// operations those took. `None` without a finite bound for both.
    #[doc(hidden)]
    pub fn stamp_rounding(&self) -> Option<StampRounding> {
        StampRecord::rounding(&self.stamps, &self.program, |record| {
            let ctx = Context::transient(&record.node_values, &record.branch_values, record.time)
                .with_frequency(self.frequency)
                .with_temperature(self.temperature)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect)
                .with_ieee_logarithm();
            self.vm.rounding_bound(&self.program, &ctx)
        })
    }

    /// Keep what the rounding of this stamp's values depends on, the stamp
    /// at `solution` and `time` whose linearization just finished, and the
    /// previous stamp's beside it.
    fn record_stamp(&mut self, solution: &[Value], time: Value) {
        let affine = affine_rounding(
            self.linearized_value,
            self.node_partials
                .iter()
                .zip(&self.node_bindings)
                .chain(self.branch_partials.iter().zip(&self.branch_bindings)),
            solution,
        );
        self.stamps.swap(0, 1);
        self.stamps[0].record(&self.node_values, &self.branch_values, time, affine);
    }

    /// Set the circuit temperature (degrees Celsius) surfaced as `temper`.
    pub fn set_temperature(&mut self, temperature: Value) {
        self.linearized_at = None;
        self.temperature = temperature;
        self.refresh_moduli();
    }

    pub fn set_frequency(&mut self, frequency: Value) {
        self.linearized_at = None;
        self.frequency = frequency;
    }

    /// Whether this source's resolved expression depends on `FREQ`/`HERTZ`.
    #[inline]
    #[doc(hidden)]
    pub fn is_frequency_dependent(&self) -> bool {
        self.frequency_dependent
    }

    #[doc(hidden)]
    pub fn dynamic_state_descriptor_gap(&self) -> Option<&'static str> {
        expression_descriptor_gap(
            &self.ast,
            self.program.sdt_count,
            self.is_solution_dependent(),
        )
    }

    pub fn set_gmin(&mut self, gmin: Value) {
        self.linearized_at = None;
        self.gmin = gmin;
    }

    /// Leave the expression's partials out of every Jacobian and
    /// small-signal stamp; see [`BehavioralVoltageSource::set_jacobian`].
    #[doc(hidden)]
    pub fn set_jacobian(&mut self, jacobian: bool) {
        self.jacobian = jacobian;
    }

    /// The dialect the expression is evaluated in.
    pub fn expression_dialect(&self) -> ExpressionDialect {
        self.expression_dialect
    }

    /// Set dialect-specific expression-function semantics.
    pub fn set_expression_dialect(&mut self, dialect: ExpressionDialect) {
        self.constant_partials.forget();
        self.linearized_at = None;
        self.expression_dialect = dialect;
        self.refresh_moduli();
    }

    /// Mark this current expression as the constitutive law of a two-terminal
    /// device (currently a solution-dependent resistor), rather than an
    /// independent behavioral current source.
    #[doc(hidden)]
    pub fn enable_two_terminal_observables(&mut self) {
        self.two_terminal_observables = true;
    }

    #[doc(hidden)]
    pub fn has_two_terminal_observables(&self) -> bool {
        self.two_terminal_observables
    }

    /// Identify a time-independent, offset-free voltage difference with
    /// a constant gain, before the circuit binds its branch references.
    /// Dynamic instructions and independent device models retain their
    /// own evaluations. Only an affine proof permits using the derivatives
    /// at zero as the coefficients over the whole operating range.
    #[doc(hidden)]
    pub fn static_differential_conductance(&self) -> Option<(&str, &str, Value)> {
        use Instruction::{Add, Div, Dup, LoadVoltage, Mul, Neg, PushConst, Sub};
        if !self.jacobian
            || self.two_terminal_observables
            || !(1..=2).contains(&self.program.node_map.len())
            || !self.program.small_signal_constants.is_empty()
            || !self.program.instructions.iter().all(|op| {
                matches!(
                    op,
                    PushConst(_) | LoadVoltage(_) | Add | Sub | Mul | Div | Neg | Dup
                )
            })
            || unknown_dependence(&self.ast) != UnknownDependence::Affine
        {
            return None;
        }
        let coefficient = |index| {
            let context = BehavioralDerivativeContext {
                program: &self.program,
                node_values: &[0.; 2][..self.program.node_map.len()],
                branch_values: &[],
                time: 0.,
                frequency: 0.,
                temperature: self.temperature,
                gmin: self.gmin,
                expression_dialect: self.expression_dialect,
                logarithm_domain: LogarithmDomain::Ieee,
                target: DerivativeTarget::Node(index),
            };
            let (offset, derivative) = eval_behavioral_expr_with_derivative(&self.ast, &context)?;
            (offset == 0.).then_some(derivative.binary64())
        };
        let mut nodes = self.program.node_map.iter();
        let (first, &i) = nodes.next()?;
        let gain = coefficient(i)?;
        let second = match nodes.next() {
            Some((name, &j)) if coefficient(j)? == -gain => name.as_str(),
            Some(_) => return None,
            None => "0",
        };
        (gain.is_finite() && gain.recip().is_finite()).then_some((first, second, gain))
    }

    #[inline]
    fn derivative_step(base: Value) -> Value {
        DERIVATIVE_ABS_STEP + DERIVATIVE_REL_STEP * base.abs().max(1.0)
    }

    #[inline]
    fn estimate_node_partial(
        &mut self,
        idx: usize,
        f0: Value,
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        let base = self.node_values[idx];
        let h = Self::derivative_step(base);
        self.node_values[idx] = base + h;
        let fp = self.evaluate_with_cached_inputs(time);
        self.node_values[idx] = base - h;
        let fm = self.evaluate_with_cached_inputs(time);
        self.node_values[idx] = base;

        let df = finite_difference_with_one_sided_fallback(f0, fp, fm, h).ok_or_else(|| {
            self.nonfinite_error(
                format!("node derivative {idx} (no finite difference exists)"),
                time,
                Value::NAN,
            )
        })?;
        Ok(df)
    }

    #[inline]
    fn estimate_branch_partial(
        &mut self,
        idx: usize,
        f0: Value,
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        let base = self.branch_values[idx];
        let h = Self::derivative_step(base);
        self.branch_values[idx] = base + h;
        let fp = self.evaluate_with_cached_inputs(time);
        self.branch_values[idx] = base - h;
        let fm = self.evaluate_with_cached_inputs(time);
        self.branch_values[idx] = base;

        let df = finite_difference_with_one_sided_fallback(f0, fp, fm, h).ok_or_else(|| {
            self.nonfinite_error(
                format!("branch-current derivative {idx} (no finite difference exists)"),
                time,
                Value::NAN,
            )
        })?;
        Ok(df)
    }

    fn linearize_expression(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<Value, BehavioralEvaluationError> {
        self.refresh_expression_inputs(solution);
        if let Some(plan) = self.dc_inputs.as_mut()
            && plan.active()
        {
            let context = Context::transient(&self.node_values, &self.branch_values, time)
                .with_frequency(self.frequency)
                .with_temperature(self.temperature)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect);
            let (value, affine) = Arc::make_mut(plan).linearize(
                context,
                self.jacobian,
                &mut self.node_partials,
                &mut self.branch_partials,
            )?;
            self.linearized_at = Some(time);
            self.linearized_affine = affine;
            self.linearized_value = value;
            return Ok(affine);
        }
        let compiled = self.linearize_compiled(time);
        if let Some(Linearized {
            value,
            partials: Partials::Computed,
        }) = compiled
            && !self.constant_partials.eligible
            && let Some(affine) = affine_of_compiled(
                value,
                [
                    (&self.node_bindings, &mut self.node_partials),
                    (&self.branch_bindings, &mut self.branch_partials),
                ],
                self.expression_dialect,
                solution,
            )
        {
            self.linearized_at = (self.program.sdt_count == 0).then_some(time);
            self.linearized_affine = affine;
            self.linearized_value = value;
            return Ok(affine);
        }
        let f0 = match compiled {
            Some(linearized) => linearized.value,
            None => self.evaluate_with_cached_inputs(time),
        };

        if !f0.is_finite() {
            self.node_partials.fill(0.0);
            self.branch_partials.fill(0.0);
            self.linearized_affine = 0.0;
            self.linearized_value = 0.0;
            return Err(self.nonfinite_error("expression value", time, f0));
        }

        if !self.jacobian {
            self.node_partials.fill(0.0);
            self.branch_partials.fill(0.0);
        } else if let Some((node_partials, branch_partials)) = self.constant_partials.get() {
            self.node_partials.copy_from_slice(node_partials);
            self.branch_partials.copy_from_slice(branch_partials);
        } else {
            let environment = BehavioralEnvironment {
                time,
                frequency: self.frequency,
                temperature: self.temperature,
                gmin: self.gmin,
                expression_dialect: self.expression_dialect,
                logarithm_domain: LogarithmDomain::Ieee,
            };
            let compiled = compiled.map(|linearized| linearized.partials);
            if compiled.is_none() {
                self.analytic_partials.evaluate(
                    &self.ast,
                    &self.program,
                    &self.node_values,
                    &self.branch_values,
                    environment,
                );
            }
            let mut analytic_everywhere = true;
            for idx in 0..self.node_bindings.len() {
                self.node_partials[idx] = if self.node_bindings[idx].is_some() {
                    let analytic = compiled_partial(
                        compiled,
                        self.node_partials[idx],
                        self.expression_dialect,
                    )
                    .unwrap_or_else(|| {
                        self.analytic_partials.node(idx).unwrap_or_else(|| {
                            analytic_expression_partial(
                                &self.ast,
                                &self.program,
                                &self.node_values,
                                &self.branch_values,
                                environment,
                                DerivativeTarget::Node(idx),
                            )
                        })
                    });
                    analytic_everywhere &= analytic.is_some();
                    analytic
                        .or_else(|| self.integral_partial(time, DerivativeTarget::Node(idx)))
                        .map(Ok)
                        .unwrap_or_else(|| self.estimate_node_partial(idx, f0, time))?
                } else {
                    0.0
                };
            }
            for idx in 0..self.branch_bindings.len() {
                self.branch_partials[idx] = if self.branch_bindings[idx].is_some() {
                    let analytic = compiled_partial(
                        compiled,
                        self.branch_partials[idx],
                        self.expression_dialect,
                    )
                    .unwrap_or_else(|| {
                        self.analytic_partials.branch(idx).unwrap_or_else(|| {
                            analytic_expression_partial(
                                &self.ast,
                                &self.program,
                                &self.node_values,
                                &self.branch_values,
                                environment,
                                DerivativeTarget::Branch(idx),
                            )
                        })
                    });
                    analytic_everywhere &= analytic.is_some();
                    analytic
                        .or_else(|| self.integral_partial(time, DerivativeTarget::Branch(idx)))
                        .map(Ok)
                        .unwrap_or_else(|| self.estimate_branch_partial(idx, f0, time))?
                } else {
                    0.0
                };
            }
            self.constant_partials.retain(
                analytic_everywhere,
                (&self.node_bindings, &self.node_partials),
                (&self.branch_bindings, &self.branch_partials),
            );
        }

        let mut affine = f0;
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let term = self.node_partials[idx] * solution[*global_idx];
                if !term.is_finite() {
                    return Err(self.nonfinite_error(
                        format!("node affine product {idx}"),
                        time,
                        term,
                    ));
                }
                affine -= term;
                if !affine.is_finite() {
                    return Err(self.nonfinite_error("affine linearization", time, affine));
                }
            }
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let term = self.branch_partials[idx] * solution[*global_idx];
                if !term.is_finite() {
                    return Err(self.nonfinite_error(
                        format!("branch-current affine product {idx}"),
                        time,
                        term,
                    ));
                }
                affine -= term;
                if !affine.is_finite() {
                    return Err(self.nonfinite_error("affine linearization", time, affine));
                }
            }
        }
        self.linearized_affine = affine;
        self.linearized_value = f0;
        self.linearized_at = (self.program.sdt_count == 0).then_some(time);
        Ok(affine)
    }

    /// Refresh the linearization (value and partials) at the given
    /// operating point for small-signal assembly. AC has no time axis;
    /// expressions see t = 0.
    #[doc(hidden)]
    pub fn linearize_at(&mut self, solution: &[Value]) -> Result<(), BehavioralEvaluationError> {
        self.linearize_at_time(solution, 0.0)
    }

    /// Refresh the instantaneous value and partials on a periodic time grid.
    pub(crate) fn linearize_at_time(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.frequency = 0.0;
        self.linearize_expression(solution, time)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn linearize_at_frequency(
        &mut self,
        solution: &[Value],
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        if !self.frequency_dependent {
            return Ok(());
        }
        self.frequency = frequency;
        self.linearize_expression(solution, 0.0)?;
        Ok(())
    }

    /// Linearize at an arbitrary state and frequency. Unlike
    /// [`Self::linearize_at_frequency`], this always refreshes the Jacobian
    /// because the supplied state may have changed.
    #[doc(hidden)]
    pub fn linearize_at_state_and_frequency(
        &mut self,
        solution: &[Value],
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.linearize_at_state_time_and_frequency(solution, 0.0, frequency)
    }

    /// Linearize at a state, an instant and a frequency: an expression of
    /// `time` takes its value at that instant, as on a periodic orbit. The
    /// integrals are held until [`Self::prepare_integral_small_signal`] lets
    /// them answer.
    #[doc(hidden)]
    pub fn linearize_at_state_time_and_frequency(
        &mut self,
        solution: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.frequency = frequency;
        self.linearize_expression(solution, time)?;
        self.integral_small_signal = None;
        Ok(())
    }

    /// Visit the cached linearized partials as `(solution_index, df/dx)`
    /// pairs. Valid after `linearize_at` (or any stamp call).
    #[doc(hidden)]
    pub fn linearized_partials(&self) -> impl Iterator<Item = (usize, Value)> + '_ {
        self.node_bindings
            .iter()
            .zip(&self.node_partials)
            .chain(self.branch_bindings.iter().zip(&self.branch_partials))
            .filter_map(|(binding, df)| binding.map(|idx| (idx, *df)))
    }

    fn linearized_expression_value(&self, solution: &[Value], stamped: bool) -> Value {
        let record = &self.stamps[0];
        let (nodes, branches) = if stamped && record.affine.is_some() {
            (&record.node_values, &record.branch_values)
        } else {
            (&self.node_values, &self.branch_values)
        };
        let change = tangent_change(solution, &self.node_bindings, &self.node_partials, nodes)
            + tangent_change(
                solution,
                &self.branch_bindings,
                &self.branch_partials,
                branches,
            );
        let predicted = self.linearized_value + change;
        if predicted.is_finite() {
            return predicted;
        }
        // A difference of opposite-sign finite inputs can overflow even
        // when the products in the affine form are representable.
        self.linearized_partials()
            .fold(self.linearized_affine, |sum, (i, df)| {
                sum + df * solution.get(i).copied().unwrap_or_default()
            })
    }

    fn linearization_converged(
        &mut self,
        solution: &[Value],
        time: Value,
        reltol: Value,
        abstol: Value,
    ) -> Result<bool, BehavioralEvaluationError> {
        let linearized = self.linearized_expression_value(solution, true);
        let actual = self.evaluate(solution, time)?;
        if !linearized.is_finite() {
            return Err(self.nonfinite_error("cached linearized value", time, linearized));
        }
        Ok(linearization_values_converged(
            actual, linearized, reltol, abstol,
        ))
    }

    /// Linearize at a transient iterate, as [`Self::stamp`] does: the value
    /// there into `value`, and the slopes into the next of `slopes`. The
    /// answer is [`Self::linearization_converged`]'s of the linearization
    /// before, by the relative and absolute tolerance of `judged`.
    fn follow(
        &mut self,
        solution: &[Value],
        time: Value,
        judged: Option<(Value, Value)>,
        value: &mut Value,
        slopes: &mut std::slice::IterMut<'_, Value>,
    ) -> Result<bool, BehavioralEvaluationError> {
        let foretold = judged.map(|_| self.linearized_expression_value(solution, false));
        if let Some(foretold) = foretold.filter(|foretold| !foretold.is_finite()) {
            return Err(self.nonfinite_error("cached linearized value", time, foretold));
        }
        self.linearize_expression(solution, time)?;
        *value = self.linearized_value;
        for ((_, partial), slope) in self.linearized_partials().zip(slopes) {
            *slope = partial;
        }
        Ok(judged
            .zip(foretold)
            .is_some_and(|((reltol, abstol), foretold)| {
                linearization_values_converged(*value, foretold, reltol, abstol)
            }))
    }

    /// Stamp linearized behavioral current source into matrix and RHS.
    pub fn stamp(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_current::<false>(matrix, rhs, solution, time, &mut [], [usize::MAX; 2])
    }

    fn stamp_current<const CORRECTION: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        errors: &mut [Value],
        slots: [usize; 2],
    ) -> Result<(), BehavioralEvaluationError> {
        let affine = self.linearize_expression(solution, time)?;
        let current = if CORRECTION {
            correction_value(&self.dc_inputs, self.linearized_value)
        } else {
            affine
        };
        self.record_stamp(solution, time);
        self.stamp_current_slopes(matrix, time)?;
        self.stamp_current_rhs(rhs, time, current, |side, _, sum, term| {
            if let Some(error) = errors.get_mut(slots[side]) {
                crate::numerics::compensated_add(sum, error, term);
            } else {
                *sum += term;
            }
        })
    }

    fn stamp_current_slopes(
        &self,
        matrix: &mut StaticMatrix,
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        let np = self.node_pos;
        let nn = self.node_neg;

        // Current source orientation: I flows from n+ to n-.
        // Linearized form:
        // I(x) ~= affine + sum(df/dx * x)
        // KCL rows:
        // row(n+) += -I(x), row(n-) += +I(x)
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let df = self.node_partials[idx];
                if df != 0.0 {
                    if np > 0 {
                        try_stamp_behavioral_matrix_coefficient(
                            matrix,
                            BehavioralMatrixEntry {
                                row: np - 1,
                                column: *global_idx,
                                coefficient: df,
                            },
                            "current",
                            &self.name,
                            time,
                            self.frequency,
                        )?;
                    }
                    if nn > 0 {
                        try_stamp_behavioral_matrix_coefficient(
                            matrix,
                            BehavioralMatrixEntry {
                                row: nn - 1,
                                column: *global_idx,
                                coefficient: -df,
                            },
                            "current",
                            &self.name,
                            time,
                            self.frequency,
                        )?;
                    }
                }
            }
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            if let Some(global_idx) = binding {
                let df = self.branch_partials[idx];
                if df != 0.0 {
                    if np > 0 {
                        try_stamp_behavioral_matrix_coefficient(
                            matrix,
                            BehavioralMatrixEntry {
                                row: np - 1,
                                column: *global_idx,
                                coefficient: df,
                            },
                            "current",
                            &self.name,
                            time,
                            self.frequency,
                        )?;
                    }
                    if nn > 0 {
                        try_stamp_behavioral_matrix_coefficient(
                            matrix,
                            BehavioralMatrixEntry {
                                row: nn - 1,
                                column: *global_idx,
                                coefficient: -df,
                            },
                            "current",
                            &self.name,
                            time,
                            self.frequency,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn stamp_current_rhs(
        &mut self,
        rhs: &mut [Value],
        time: Value,
        current: Value,
        mut add: impl FnMut(usize, usize, &mut Value, Value),
    ) -> Result<(), BehavioralEvaluationError> {
        let (np, nn) = (self.node_pos, self.node_neg);
        if np == nn {
            return Ok(());
        }
        for (side, node, term, label) in [
            (0, np, -current, "positive-node RHS stamp"),
            (1, nn, current, "negative-node RHS stamp"),
        ] {
            let Some(row) = node.checked_sub(1) else {
                continue;
            };
            let sum = rhs.get_mut(row).ok_or_else(|| {
                self.stamp_error(time, format!("RHS row {row} is outside the MNA system"))
            })?;
            add(side, row, sum, term);
            if !sum.is_finite() {
                return Err(self.nonfinite_error(label, time, *sum));
            }
            self.stamps[0].rows[side] = sum.abs();
        }
        Ok(())
    }
}

/// The rounding of a behavioral source's stamped value: see
/// [`BehavioralVoltageSource::stamp_rounding`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StampRounding {
    /// The bound, in units of the unit roundoff, every row the source
    /// stamps carries.
    pub bound: Value,
    /// What each node row carries on top: the magnitude of its right-hand
    /// side after the two stamps added the current to it.
    pub rows: [Value; 2],
    /// The expression instructions the bound walked.
    pub instructions: usize,
    /// The further correctly rounded operations it summed.
    pub operations: usize,
}

/// What the rounding of one stamp's values depends on besides the
/// expression's bytecode: the inputs and time the expression was evaluated
/// at, the rounding of forming the affine term, and each node row's
/// magnitude after the stamp added a current to it.
#[derive(Clone, Debug, Default, PartialEq)]
struct StampRecord {
    node_values: Vec<Value>,
    branch_values: Vec<Value>,
    time: Value,
    /// [`affine_rounding`]'s bound and operations; `None` before any stamp,
    /// or where a product was not finite.
    affine: Option<(Value, usize)>,
    rows: [Value; 2],
}

impl StampRecord {
    fn record(
        &mut self,
        node_values: &[Value],
        branch_values: &[Value],
        time: Value,
        affine: Option<(Value, usize)>,
    ) {
        self.node_values.clear();
        self.node_values.extend_from_slice(node_values);
        self.branch_values.clear();
        self.branch_values.extend_from_slice(branch_values);
        self.time = time;
        self.affine = affine;
        self.rows = [0.0; 2];
    }

    /// The two records' rounding summed, `expression` giving a record's
    /// running bound.
    fn rounding(
        records: &[StampRecord; 2],
        program: &CompiledExpr,
        expression: impl Fn(&StampRecord) -> Option<Value>,
    ) -> Option<StampRounding> {
        let mut bound = 0.0;
        let mut rows = [0.0; 2];
        let mut operations = 0;
        for record in records {
            let (affine, summed) = record.affine?;
            bound += expression(record)? + affine;
            rows[0] += record.rows[0];
            rows[1] += record.rows[1];
            operations = operations.max(summed);
        }
        Some(StampRounding {
            bound,
            rows,
            instructions: program.instructions.len(),
            operations: operations + 1,
        })
    }
}

/// The rounding, in units of the unit roundoff, of forming the affine term
/// `value - sum(g * x)` in the order a stamp forms it: each product and
/// each difference rounds by at most its magnitude. A zero product and
/// subtracting it are exact. Returns the bound and the operations it took
/// to sum; `None` where a product is not finite.
fn affine_rounding<'a>(
    value: Value,
    partials: impl Iterator<Item = (&'a Value, &'a Option<usize>)>,
    solution: &[Value],
) -> Option<(Value, usize)> {
    let mut affine = value;
    let mut bound = 0.0;
    let mut operations = 0;
    for (&partial, binding) in partials {
        let Some(column) = *binding else {
            continue;
        };
        let term = partial * *solution.get(column)?;
        if term == 0.0 {
            continue;
        }
        affine -= term;
        bound += term.abs() + affine.abs();
        operations += 2;
    }
    bound.is_finite().then_some((bound, operations))
}

/// Only stateful operations require the general transient path. Both the
/// interpreter and the compiled kernel supply a value and its partials.
fn is_memoryless(program: &CompiledExpr) -> bool {
    program.sdt_count == 0
        && !(program.instructions.iter())
            .any(|instruction| matches!(instruction, Instruction::SeededRandom(..)))
}

/// What [`BehavioralSources::linearizations_converged`] judges by.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct LinearizationTolerances {
    pub relative: Value,
    pub voltage: Value,
    pub current: Value,
}

/// Cached incidence and per-assembly scratch. Kept outside the behavioral
/// history so timestep retries never copy the compensation vector.
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct BehavioralRhs {
    incidence: Option<Arc<super::current_rows::CurrentRows>>,
    mixed: bool,
    errors: Vec<Value>,
}

/// Storage for behavioral sources (not SoA due to compiled programs)
#[derive(Debug, Default)]
pub struct BehavioralSources {
    pub voltage_sources: Vec<BehavioralVoltageSource>,
    pub current_sources: Vec<BehavioralCurrentSource>,
}

impl BehavioralSources {
    /// Every source's `smallsig()` reads 1 from here on: the circuit is about
    /// to solve the operating point of a `.ac` or `.noise` analysis.
    #[doc(hidden)]
    pub fn enter_small_signal_analysis(&mut self) {
        self.voltage_sources
            .iter_mut()
            .for_each(BehavioralVoltageSource::enter_small_signal_analysis);
        self.current_sources
            .iter_mut()
            .for_each(BehavioralCurrentSource::enter_small_signal_analysis);
    }
}

/// Written out so that `clone_from` reaches each source's own `clone_from`:
/// a derived `clone_from` is `*self = source.clone()`, which would rebuild
/// every source of the transient's per-step rollback image.
impl Clone for BehavioralSources {
    fn clone(&self) -> Self {
        let Self {
            voltage_sources,
            current_sources,
        } = self;
        Self {
            voltage_sources: voltage_sources.clone(),
            current_sources: current_sources.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            voltage_sources,
            current_sources,
        } = source;
        self.voltage_sources.clone_from(voltage_sources);
        self.current_sources.clone_from(current_sources);
    }
}

/// Evaluated operator frames for an unchanged behavioral-source topology.
/// Dropping the candidate leaves every source's accepted VM state intact.
#[must_use]
#[doc(hidden)]
pub struct PreparedBehavioralStep {
    voltage: Vec<Vm>,
    current: Vec<Vm>,
}

impl BehavioralSources {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_voltage(&mut self, source: BehavioralVoltageSource) {
        self.voltage_sources.push(source);
    }

    pub fn add_current(&mut self, source: BehavioralCurrentSource) {
        self.current_sources.push(source);
    }

    /// Update the live solver GMIN seen by every retained expression.
    pub fn set_gmin(&mut self, gmin: Value) {
        for source in &mut self.voltage_sources {
            source.set_gmin(gmin);
        }
        for source in &mut self.current_sources {
            source.set_gmin(gmin);
        }
    }

    /// Resolve expression V(...) and I(...) references for all behavioral sources.
    pub fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), BehavioralReferenceError>
    where
        FN: Fn(&str) -> Option<usize> + Copy,
        FB: Fn(&str) -> BehavioralBranchResolution + Copy,
    {
        for source in &mut self.voltage_sources {
            source.bind_references(resolve_node, resolve_branch)?;
        }
        for source in &mut self.current_sources {
            source.bind_references(resolve_node, resolve_branch)?;
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.voltage_sources.is_empty() && self.current_sources.is_empty()
    }

    /// Total number of B-element instances, of either orientation.
    pub fn len(&self) -> usize {
        self.voltage_sources.len() + self.current_sources.len()
    }

    #[doc(hidden)]
    pub fn has_solution_dependent_sources(&self) -> bool {
        self.voltage_sources
            .iter()
            .any(BehavioralVoltageSource::is_solution_dependent)
            || self
                .current_sources
                .iter()
                .any(BehavioralCurrentSource::is_solution_dependent)
    }

    #[doc(hidden)]
    pub fn linearizations_converged(
        &mut self,
        solution: &[Value],
        time: Value,
        reltol: Value,
        voltage_abstol: Value,
        current_abstol: Value,
    ) -> Result<bool, BehavioralEvaluationError> {
        for source in &mut self.voltage_sources {
            if !source.linearization_converged(solution, time, reltol, voltage_abstol)? {
                return Ok(false);
            }
        }
        for source in &mut self.current_sources {
            if !source.linearization_converged(solution, time, reltol, current_abstol)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether every source is an expression of node voltages, branch
    /// currents and the time, without a memory of its own.
    #[doc(hidden)]
    pub fn are_memoryless(&self) -> bool {
        (self.voltage_sources.iter().map(|source| &source.program))
            .chain(self.current_sources.iter().map(|source| &source.program))
            .all(|program| is_memoryless(program))
    }

    /// Linearize every source at a transient iterate, as its stamp does: the
    /// value of each into `values`, the voltage sources first, and its slopes
    /// into `slopes`, end to end, each source's in the order of its
    /// `bound_solution_indices`. With `judged`, where the sources stand
    /// linearized at the iterate this one was solved from, the answer is that
    /// of [`Self::linearizations_converged`].
    #[doc(hidden)]
    pub fn linearize_transient(
        &mut self,
        solution: &[Value],
        time: Value,
        judged: Option<LinearizationTolerances>,
        values: &mut [Value],
        slopes: &mut [Value],
    ) -> Result<bool, BehavioralEvaluationError> {
        let (of_voltages, of_currents) = values.split_at_mut(self.voltage_sources.len());
        let mut slopes = slopes.iter_mut();
        let mut converged = true;
        let judged_by = judged.map(|by| (by.relative, by.voltage));
        for (source, value) in self.voltage_sources.iter_mut().zip(of_voltages) {
            converged &= source.follow(solution, time, judged_by, value, &mut slopes)?;
        }
        let judged_by = judged.map(|by| (by.relative, by.current));
        for (source, value) in self.current_sources.iter_mut().zip(of_currents) {
            converged &= source.follow(solution, time, judged_by, value, &mut slopes)?;
        }
        Ok(converged)
    }

    /// Forget the exact voltages of sources of the time alone, as before
    /// anything was evaluated at the latest time.
    #[doc(hidden)]
    pub fn forget_exact_constraints(&mut self) {
        for source in &mut self.voltage_sources {
            source.invalidate_cached_exact_constraint();
        }
    }

    /// Commit stateful expression operators once at a successful timestep.
    #[doc(hidden)]
    pub fn accept_transient_step(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        let prepared = self.prepare_transient_step(solution, time)?;
        self.commit_transient_step(prepared);
        Ok(())
    }

    #[doc(hidden)]
    pub fn prepare_transient_step(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> Result<PreparedBehavioralStep, BehavioralEvaluationError> {
        let voltage = self
            .voltage_sources
            .iter_mut()
            .map(|source| source.prepare_transient_step(solution, time))
            .collect::<Result<_, _>>()?;
        let current = self
            .current_sources
            .iter_mut()
            .map(|source| source.prepare_transient_step(solution, time))
            .collect::<Result<_, _>>()?;
        Ok(PreparedBehavioralStep { voltage, current })
    }

    /// Promote already evaluated frames; no expression is executed here.
    #[doc(hidden)]
    pub fn commit_transient_step(&mut self, prepared: PreparedBehavioralStep) {
        debug_assert_eq!(self.voltage_sources.len(), prepared.voltage.len());
        debug_assert_eq!(self.current_sources.len(), prepared.current.len());
        for (source, vm) in self.voltage_sources.iter_mut().zip(prepared.voltage) {
            source.vm = vm;
        }
        for (source, vm) in self.current_sources.iter_mut().zip(prepared.current) {
            source.vm = vm;
        }
    }

    /// Add to `floors`, one entry per row of the system, the rounding a
    /// residual test must allow each row for the behavioral source values
    /// the two latest stamps put into it.
    ///
    /// A Newton candidate solves the system stamped at the iterate before
    /// it, so even its exact residual is that stamp's rounding, and the
    /// residual computed at the candidate, after restamping there, adds the
    /// new stamp's own. A source's value moves into its rows through the
    /// affine term and, for a current source, one addition to each node's
    /// right-hand side; the stamp's multiplier is +1 or -1, exact. So a
    /// row's allowance is `u * phi * (mu + a + r)` over both stamps of the
    /// sources stamping it: `mu` and `a` from
    /// [`BehavioralVoltageSource::stamp_rounding`], `r` the right-hand
    /// side's magnitude after the addition (0 for a voltage source, whose
    /// branch row is assigned), and `phi` the inflation
    /// [`rounding_bound_inflation`] gives for the instructions and
    /// operations behind it, here also the addition, the two sums and one
    /// addition into the row for every source. The products `g * x` of the
    /// row's matrix side are the residual test's own rounding floor's.
    ///
    /// A row one of whose sources has no finite bound gets no allowance at
    /// all: nothing bounds that source's rounding there.
    #[doc(hidden)]
    pub fn add_rounding_floors(&self, num_nodes: usize, floors: &mut [Value]) {
        let unit_roundoff = Value::EPSILON / 2.0;
        let sources = self.len();
        let mut add = |row: usize, rounding: Option<StampRounding>, side: usize| {
            let Some(floor) = floors.get_mut(row) else {
                return;
            };
            let allowance = rounding.and_then(|rounding| {
                let inflation = rounding_bound_inflation(
                    rounding.instructions,
                    rounding.operations + 3 + sources,
                )?;
                let stamped = rounding.rows.get(side).copied().unwrap_or(0.0);
                Some(unit_roundoff * (inflation * (rounding.bound + stamped)))
            });
            *floor += allowance.unwrap_or(Value::NAN);
        };
        for source in &self.voltage_sources {
            if let Some(row) = (num_nodes + source.branch_ordinal).checked_sub(1) {
                add(row, source.stamp_rounding(), usize::MAX);
            }
        }
        for source in &self.current_sources {
            let rounding = source.stamp_rounding();
            for (side, node) in [source.node_pos, source.node_neg].into_iter().enumerate() {
                if let Some(row) = node.checked_sub(1) {
                    add(row, rounding, side);
                }
            }
        }
        for floor in floors.iter_mut() {
            if !floor.is_finite() {
                *floor = 0.0;
            }
        }
    }

    /// Stamp all behavioral sources
    pub fn stamp_all(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_all_with_scratch(
            matrix,
            rhs,
            solution,
            num_nodes,
            time,
            &mut BehavioralRhs::default(),
        )
    }

    #[doc(hidden)]
    pub fn stamp_all_with_scratch(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
        scratch: &mut BehavioralRhs,
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_system::<false>(matrix, rhs, solution, num_nodes, time, scratch)
    }

    /// Add the physical currents while the module contributions are still
    /// available. Their slopes must wait until after forming b - A*x.
    #[doc(hidden)]
    pub fn stamp_correction_currents(
        &mut self,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        mut add: impl FnMut(usize, &mut Value, Value),
    ) -> Result<(), BehavioralEvaluationError> {
        for cs in &mut self.current_sources {
            cs.linearize_expression(solution, time)?;
            cs.record_stamp(solution, time);
            cs.stamp_current_rhs(
                rhs,
                time,
                correction_value(&cs.dc_inputs, cs.linearized_value),
                |_, row, sum, term| {
                    add(row, sum, term);
                },
            )?;
        }
        Ok(())
    }

    /// Finish the same correction without evaluating any current twice.
    #[doc(hidden)]
    pub fn finish_correction_after_currents(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
    ) -> Result<(), BehavioralEvaluationError> {
        for vs in &mut self.voltage_sources {
            vs.stamp_voltage::<true>(matrix, rhs, solution, num_nodes, time)?;
        }
        for cs in &self.current_sources {
            cs.stamp_current_slopes(matrix, time)?;
        }
        Ok(())
    }

    /// With `CORRECTION`, add each source's physical `-F(x)` to the
    /// correction of the rest of the system. The same Jacobian and
    /// compensated current sums serve both coordinate systems.
    #[doc(hidden)]
    pub fn stamp_system<const CORRECTION: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
        scratch: &mut BehavioralRhs,
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_system_with_currents::<CORRECTION, false>(
            matrix,
            rhs,
            solution,
            num_nodes,
            time,
            (scratch, |_: &mut [Value]| {}),
        )
    }

    /// A mixed load keeps the rounding of every B contribution until its
    /// independent currents have been stamped. Even one B current can
    /// cancel one independent source and expose a small residual.
    #[doc(hidden)]
    pub fn stamp_system_with_currents<const CORRECTION: bool, const MIXED: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
        (scratch, independent): (&mut BehavioralRhs, impl FnOnce(&mut [Value])),
    ) -> Result<(), BehavioralEvaluationError> {
        self.stamp_system_with_row_finish::<CORRECTION, MIXED>(
            matrix,
            rhs,
            solution,
            num_nodes,
            time,
            (
                scratch,
                independent,
                |_: usize, sum: &mut Value, error: Value| *sum += error,
            ),
        )
    }

    /// Retain the final rounding error when a later source family also
    /// contributes to a shared current row.
    #[doc(hidden)]
    pub fn stamp_system_with_row_finish<const CORRECTION: bool, const MIXED: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        num_nodes: usize,
        time: Value,
        (scratch, independent, mut finish): (
            &mut BehavioralRhs,
            impl FnOnce(&mut [Value]),
            impl FnMut(usize, &mut Value, Value),
        ),
    ) -> Result<(), BehavioralEvaluationError> {
        for vs in &mut self.voltage_sources {
            vs.stamp_voltage::<CORRECTION>(matrix, rhs, solution, num_nodes, time)?;
        }
        let own_rows = [usize::MAX; 2];
        let currents = &mut self.current_sources;
        if !MIXED && currents.len() < 2 {
            if let Some(cs) = currents.first_mut() {
                cs.stamp_current::<CORRECTION>(matrix, rhs, solution, time, &mut [], own_rows)?;
            }
            independent(rhs);
            return Ok(());
        }
        let incidence = scratch.incidence.get_or_insert_with(Default::default);
        if scratch.mixed != MIXED
            || incidence.positive.len() != currents.len()
            || currents.iter().enumerate().any(|(i, source)| {
                source.node_pos != incidence.positive[i] || source.node_neg != incidence.negative[i]
            })
        {
            let (p, n) = currents.iter().map(|cs| (cs.node_pos, cs.node_neg)).unzip();
            *incidence = Arc::new(super::current_rows::CurrentRows::from_nodes(p, n, MIXED));
            scratch.mixed = MIXED;
        }
        if incidence.shared.is_empty() {
            for cs in currents {
                cs.stamp_current::<CORRECTION>(matrix, rhs, solution, time, &mut [], own_rows)?;
            }
            independent(rhs);
            return Ok(());
        }
        let errors = &mut scratch.errors;
        errors.clear();
        errors.resize(incidence.shared.len(), 0.);
        for (cs, &slots) in currents.iter_mut().zip(&incidence.slots) {
            cs.stamp_current::<CORRECTION>(matrix, rhs, solution, time, errors, slots)?;
        }
        independent(rhs);
        for (&row, &error) in incidence.shared.iter().zip(errors.iter()) {
            finish(row, &mut rhs[row], error);
            if !rhs[row].is_finite() {
                let cs = currents
                    .iter()
                    .find(|cs| cs.node_pos == row + 1 || cs.node_neg == row + 1)
                    .unwrap();
                return Err(cs.nonfinite_error("compensated RHS stamp", time, rhs[row]));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn bound_voltage_source(expression: &str) -> BehavioralVoltageSource {
        let mut source = BehavioralVoltageSource::new("Bx".to_string(), 1, 0, 1, expression)
            .expect("behavioral voltage source parses");
        source
            .bind_references(
                |name| match name {
                    "a" => Some(2),
                    "b" => Some(3),
                    _ => None,
                },
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("behavioral voltage source binds");
        source
    }

    #[test]
    fn held_differential_tangents_follow_sweeps_and_release_cleanly() {
        let mut sources = BehavioralSources::default();
        sources
            .voltage_sources
            .push(bound_voltage_source("v(a,b)^2+time*v(a,b)"));
        let mut pair = None;
        sources.dc_controls(|control| pair = Some(control));
        let pair = pair.unwrap();
        let inputs = [0., 1e18, 1e18];
        for (time, drive) in [(0., 0.25), (0., 0.5), (2., 0.5)] {
            sources.hold_dc_control(pair, Some(([inputs[1], inputs[2]], drive)));
            let src = &mut sources.voltage_sources[0];
            for _ in 0..2 {
                let affine = src.linearize_expression(&inputs, time).unwrap();
                assert_eq!(affine, -drive * drive);
                assert_eq!(src.linearized_value, drive * (drive + time));
                assert_eq!(src.node_partials, [2. * drive + time, -2. * drive - time]);
            }
            sources.hold_dc_control(pair, None);
        }
        let mut next = sources.clone();
        let src = &mut next.voltage_sources[0];
        let retained = sources.voltage_sources[0].dc_inputs.as_ref().unwrap();
        assert!(Arc::ptr_eq(src.dc_inputs.as_ref().unwrap(), retained));
        assert!(!retained.active());
        assert_eq!(src.linearize_expression(&inputs, 2.).unwrap(), 0.);
        assert_eq!(src.linearized_value, 0.);
        next.hold_dc_control(pair, Some(([inputs[1], inputs[2]], 0.75)));
        let mut saved = next.clone();
        next.hold_dc_control(pair, None);
        assert!(!retained.active());
        assert_eq!(
            next.voltage_sources[0]
                .linearize_expression(&inputs, 0.)
                .unwrap(),
            0.
        );
        assert_eq!(
            saved.voltage_sources[0]
                .linearize_expression(&inputs, 0.)
                .unwrap(),
            -0.75 * 0.75
        );
        next.clone_from(&saved);
        saved.hold_dc_control(pair, None);
        assert_eq!(
            next.voltage_sources[0]
                .linearize_expression(&inputs, 0.)
                .unwrap(),
            -0.75 * 0.75
        );
    }

    fn partial_bits(source: &BehavioralVoltageSource) -> Vec<(usize, u64)> {
        source
            .linearized_partials()
            .map(|(index, partial)| (index, partial.to_bits()))
            .collect()
    }

    #[test]
    fn constant_partials_are_reused_bit_for_bit_and_match_a_fresh_evaluation() {
        let expression = "(v(a)/2 + v(b)/4)*3 - v(a)/1024 + sin(time)";
        let mut source = bound_voltage_source(expression);
        source
            .linearize_expression(&[0.0, 0.7, -1.3], 1.0e-6)
            .expect("finite linearization");
        assert!(
            source.constant_partials.get().is_some(),
            "an affine expression keeps its partials"
        );
        let kept = partial_bits(&source);

        let solution = [0.0, -4.25e3, 3.0e-9];
        let time = 2.5e-3;
        let reused = source
            .linearize_expression(&solution, time)
            .expect("finite reuse");
        let mut fresh = bound_voltage_source(expression);
        let evaluated = fresh
            .linearize_expression(&solution, time)
            .expect("finite fresh linearization");
        assert_eq!(partial_bits(&source), kept);
        assert_eq!(partial_bits(&source), partial_bits(&fresh));
        assert_eq!(reused.to_bits(), evaluated.to_bits());
    }

    #[test]
    fn only_affine_expressions_with_constant_coefficients_keep_partials() {
        for expression in [
            "v(a)*v(b)",
            "v(a)*time",
            "v(a)/v(b)",
            "abs(v(a))",
            "v(a) > 0 ? 1 : -1",
            "v(a)*temper",
            "v(a) - v(a)",
        ] {
            let mut source = bound_voltage_source(expression);
            source
                .linearize_expression(&[0.0, 0.7, 1.3], 1.0e-6)
                .expect("finite linearization");
            assert!(
                source.constant_partials.get().is_none(),
                "{expression} must be re-differentiated at every iterate"
            );
        }
        assert_eq!(
            unknown_dependence(&parse_expression_strict("2*(v(a)-1)/4").expect("parses")),
            UnknownDependence::Affine
        );
        assert_eq!(
            unknown_dependence(&parse_expression_strict("time*3").expect("parses")),
            UnknownDependence::Varying
        );
    }

    #[test]
    fn rebinding_or_a_dialect_change_discards_constant_partials() {
        let mut source = bound_voltage_source("v(a)/2 + v(b)");
        source
            .linearize_expression(&[0.0, 1.0, 2.0], 0.0)
            .expect("finite linearization");
        assert!(source.constant_partials.get().is_some());
        source.set_expression_dialect(ExpressionDialect::Xyce);
        assert!(source.constant_partials.get().is_none());
        source
            .linearize_expression(&[0.0, 1.0, 2.0], 0.0)
            .expect("finite linearization");
        assert!(source.constant_partials.get().is_some());
        source
            .bind_references(
                |name| (name == "a" || name == "b").then_some(2),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("rebinds");
        assert!(source.constant_partials.get().is_none());
    }

    #[test]
    fn exact_voltage_constraint_requires_same_time_and_no_solution_dependencies() {
        let mut prescribed = BehavioralVoltageSource::new("Bfixed".to_string(), 1, 0, 1, "3.25")
            .expect("constant behavioral voltage source parses");
        let time = 1.25;
        prescribed
            .linearize_expression(&[], time)
            .expect("finite prescribed voltage");

        assert_eq!(prescribed.cached_exact_constraint_at(time), Some(3.25));
        assert_eq!(
            prescribed.cached_exact_constraint_at(Value::from_bits(time.to_bits() + 1)),
            None,
            "a constraint from a neighboring floating-point time is stale"
        );

        let mut dependent =
            BehavioralVoltageSource::new("Bdependent".to_string(), 1, 0, 1, "v(ctrl)+1")
                .expect("solution-dependent behavioral voltage source parses");
        dependent
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("solution-dependent source binds");
        dependent
            .linearize_expression(&[2.0], time)
            .expect("finite dependent voltage");

        assert_eq!(dependent.cached_exact_constraint_at(time), None);
        assert_eq!(dependent.observed_voltage_at(&[2.0], time), None);
        dependent.record_stamp(&[2.0], time);
        assert_eq!(dependent.observed_voltage_at(&[2.0], time), Some(3.0));
        assert_eq!(dependent.observed_voltage_at(&[1.0], time), None);
        assert_eq!(dependent.observed_voltage_at(&[2.0], time + 1.), None);
        dependent.set_temperature(45.);
        assert_eq!(dependent.observed_voltage_at(&[2.0], time), None);
    }

    #[test]
    fn exact_voltage_constraint_cache_is_invalidated_by_context_changes_and_nonfinite_values() {
        let mut source =
            BehavioralVoltageSource::new("Bcontext".to_string(), 1, 0, 1, "temper+freq+gmin")
                .expect("context-dependent behavioral voltage source parses");
        let time = 2.0;

        source
            .linearize_expression(&[], time)
            .expect("finite initial context");
        assert!(source.cached_exact_constraint_at(time).is_some());
        source.set_temperature(50.0);
        assert_eq!(source.cached_exact_constraint_at(time), None);

        source
            .linearize_expression(&[], time)
            .expect("finite temperature context");
        source.set_frequency(1.0e6);
        assert_eq!(source.cached_exact_constraint_at(time), None);

        source
            .linearize_expression(&[], time)
            .expect("finite frequency context");
        source.set_gmin(1.0e-9);
        assert_eq!(source.cached_exact_constraint_at(time), None);

        source
            .linearize_expression(&[], time)
            .expect("finite GMIN context");
        source.set_expression_dialect(ExpressionDialect::Xyce);
        assert_eq!(source.cached_exact_constraint_at(time), None);

        let mut nonfinite =
            BehavioralVoltageSource::new("Binf".to_string(), 1, 0, 1, "1e308*1e308")
                .expect("nonfinite behavioral expression parses");
        assert!(nonfinite.linearize_expression(&[], time).is_err());
        assert_eq!(nonfinite.cached_exact_constraint_at(time), None);

        let mut later_nonfinite =
            BehavioralVoltageSource::new("Blater".to_string(), 1, 0, 1, "exp(time*1000)")
                .expect("time-dependent behavioral expression parses");
        later_nonfinite
            .linearize_expression(&[], 0.0)
            .expect("initial expression is finite");
        assert!(later_nonfinite.cached_exact_constraint_at(0.0).is_some());
        assert!(later_nonfinite.evaluate(&[], 1.0).is_err());
        assert_eq!(later_nonfinite.cached_exact_constraint_at(0.0), None);
    }

    #[test]
    fn voltage_and_current_linearization_reject_nonfinite_derivatives() {
        let expression = "1e308*exp(2*v(ctrl))";
        let mut voltage = BehavioralVoltageSource::new("BV_DERIV".to_string(), 2, 0, 1, expression)
            .expect("behavioral voltage expression parses");
        voltage
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("voltage-source control binds");
        let voltage_error = voltage
            .linearize_expression(&[0.0, 0.0, 0.0], 0.0)
            .expect_err("overflowing voltage derivative must fail closed");
        assert!(voltage_error.to_string().contains("node derivative"));
        assert!(voltage_error.to_string().contains("BV_DERIV"));

        let mut current = BehavioralCurrentSource::new("BI_DERIV".to_string(), 2, 0, expression)
            .expect("behavioral current expression parses");
        current
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("current-source control binds");
        let current_error = current
            .linearize_expression(&[0.0, 0.0], 0.0)
            .expect_err("overflowing current derivative must fail closed");
        assert!(current_error.to_string().contains("node derivative"));
        assert!(current_error.to_string().contains("BI_DERIV"));
    }

    #[test]
    fn voltage_and_current_linearization_reject_nonfinite_affine_products() {
        let expression = "1.1e308*(v(ctrl)-1.7)";
        let mut voltage =
            BehavioralVoltageSource::new("BV_AFFINE".to_string(), 2, 0, 1, expression)
                .expect("behavioral voltage expression parses");
        voltage
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("voltage-source control binds");
        let voltage_error = voltage
            .linearize_expression(&[1.7, 0.0, 0.0], 0.0)
            .expect_err("overflowing voltage affine product must fail closed");
        assert!(voltage_error.to_string().contains("node affine product"));
        assert!(voltage_error.to_string().contains("BV_AFFINE"));

        let mut current = BehavioralCurrentSource::new("BI_AFFINE".to_string(), 2, 0, expression)
            .expect("behavioral current expression parses");
        current
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("current-source control binds");
        let current_error = current
            .linearize_expression(&[1.7, 0.0], 0.0)
            .expect_err("overflowing current affine product must fail closed");
        assert!(current_error.to_string().contains("node affine product"));
        assert!(current_error.to_string().contains("BI_AFFINE"));
    }

    /// A current read where the source was linearized is the linearized one,
    /// and is worked out anew once anything the expression reads is another.
    #[test]
    fn a_current_read_anew_follows_all_that_its_expression_reads() {
        let expression = "V(ctrl)*(1+time)+temper+1e12*gmin";
        let mut source = BehavioralCurrentSource::new("BI_READ".to_string(), 2, 0, expression)
            .expect("behavioral current expression parses");
        source
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("current-source control binds");
        source.set_temperature(20.0);
        source.set_gmin(1e-12);
        let read = |source: &mut BehavioralCurrentSource, at: Value, time| {
            source
                .evaluate(&[at, 0.0], time)
                .expect("current is finite")
        };
        source
            .linearize_expression(&[2.0, 0.0], 1.0)
            .expect("linearizes");
        assert_eq!(read(&mut source.clone(), 2.0, 1.0), 25.0);
        assert_eq!(read(&mut source.clone(), 3.0, 1.0), 27.0);
        assert_eq!(read(&mut source.clone(), 2.0, 2.0), 27.0);
        let mut warmer = source.clone();
        warmer.set_temperature(30.0);
        assert_eq!(read(&mut warmer, 2.0, 1.0), 35.0);
        source.set_gmin(2e-12);
        assert_eq!(read(&mut source, 2.0, 1.0), 26.0);
    }

    /// The memristor rate `5e7*v - 2.5e7*(|v+1.6| - |v-1.6|)` is exactly 0
    /// below its threshold in exact arithmetic on its own constants, with
    /// exactly zero partials, so a Newton candidate solved from a stamp at
    /// one bias and restamped at the next leaves on the integrating node's
    /// row the difference of the two stamps' rounding noise. The row's floor
    /// covers that residual at every pair of biases, is nowhere else, and
    /// stays the size of the cancelled terms: for `|v| <= 1.6` the bound walk
    /// gives at most `|5e7 v| <= 8e7` for the first product,
    /// `2.5e7 * 6.4 + 8e7 = 2.4e8` for the second (its difference of
    /// magnitudes has bound `3.2 + 3.2`), so `3.2e8` a stamp;
    /// `u * 2 * 3.2e8 < 7.2e-8`, with the inflation a few parts in 1e13.
    #[test]
    fn the_rounding_floor_covers_a_cancelling_rate_and_nothing_more() {
        let expression = "5e7*v(m)-2.5e7*(abs(v(m)+1.6)-abs(v(m)-1.6))";
        let mut sources = BehavioralSources::new();
        let mut source =
            BehavioralCurrentSource::new("Bx".to_string(), 0, 1, expression).expect("rate parses");
        source
            .bind_references(
                |name| (name == "m").then_some(2),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("rate binds");
        sources.add_current(source);
        let stamp = |sources: &mut BehavioralSources, v: Value| {
            let mut matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)])
                .expect("matrix builds");
            let mut rhs = [0.0; 2];
            sources
                .stamp_all(&mut matrix, &mut rhs, &[0.0, v], 2, 0.0)
                .expect("rate stamps");
            rhs
        };
        let mut noisy = 0;
        let mut largest_ratio: Value = 0.0;
        let bias = |step: u32| -1.59 + 3.18 * Value::from(step) / 400.0;
        for step in 1..=400 {
            let (before, v) = (bias(step - 1), bias(step));
            let solved = stamp(&mut sources, before);
            let restamped = stamp(&mut sources, v);
            let residual = restamped[0] - solved[0];
            let mut floors = [0.0; 2];
            sources.add_rounding_floors(2, &mut floors);
            assert!(
                floors[0] > 0.0 && floors[0] < 7.2e-8,
                "floor {:e} at {v}",
                floors[0]
            );
            assert_eq!(floors[1], 0.0, "the control node's row carries no rate");
            assert!(
                residual.abs() <= floors[0],
                "residual {residual:e} beyond the floor {:e} at {v}",
                floors[0]
            );
            noisy += usize::from(residual != 0.0);
            largest_ratio = largest_ratio.max(residual.abs() / floors[0]);
        }
        assert!(noisy > 100, "only {noisy} pairs left noise to cover");
        assert!(
            largest_ratio > 0.01,
            "the floor is {largest_ratio:e} of its noise"
        );
    }

    #[test]
    fn voltage_and_current_stamps_reject_nonfinite_matrix_accumulation() {
        let expression = "1e308*v(ctrl)";
        let mut voltage = BehavioralVoltageSource::new("BV_STAMP".to_string(), 2, 0, 1, expression)
            .expect("behavioral voltage expression parses");
        voltage
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("voltage-source control binds");
        let mut voltage_matrix =
            StaticMatrix::from_triplets(3, 3, &[(2, 1, 0.0), (1, 2, 0.0), (2, 0, -Value::MAX)])
                .expect("voltage stamp matrix builds");
        let voltage_error = voltage
            .stamp(&mut voltage_matrix, &mut [0.0; 3], &[1.0, 0.0, 0.0], 2, 0.0)
            .expect_err("overflowing voltage matrix accumulation must fail closed");
        let voltage_message = voltage_error.to_string();
        assert!(voltage_message.contains("BV_STAMP"));
        assert!(voltage_message.contains("matrix coefficient -100000"));

        let mut current = BehavioralCurrentSource::new("BI_STAMP".to_string(), 2, 0, expression)
            .expect("behavioral current expression parses");
        current
            .bind_references(
                |name| (name == "ctrl").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("current-source control binds");
        let mut current_matrix = StaticMatrix::from_triplets(2, 2, &[(1, 0, Value::MAX)])
            .expect("current stamp matrix builds");
        let current_error = current
            .stamp(&mut current_matrix, &mut [0.0; 2], &[1.0, 0.0], 0.0)
            .expect_err("overflowing current matrix accumulation must fail closed");
        let current_message = current_error.to_string();
        assert!(current_message.contains("BI_STAMP"));
        assert!(current_message.contains("matrix coefficient 100000"));
    }

    #[test]
    fn frequency_dependency_is_tracked_from_the_resolved_ast() {
        let voltage = BehavioralVoltageSource::new(
            "Bfreq".to_string(),
            1,
            0,
            1,
            "if(v(ctrl)>0, hertz, 2*freq)",
        )
        .expect("frequency-dependent voltage source parses");
        assert!(voltage.is_frequency_dependent());

        let probe_named_freq = BehavioralCurrentSource::new("Bprobe".to_string(), 1, 0, "v(freq)")
            .expect("probe named FREQ parses");
        assert!(!probe_named_freq.is_frequency_dependent());
    }

    #[test]
    fn per_frequency_refresh_skips_invariant_source_jacobians() {
        let mut invariant = BehavioralCurrentSource::new("Binvariant".to_string(), 1, 0, "2*v(n)")
            .expect("invariant source parses");
        invariant
            .bind_references(
                |name| (name == "n").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("invariant source binds");
        invariant
            .linearize_at(&[3.0])
            .expect("finite invariant linearization");
        let initial_partials = invariant.linearized_partials().collect::<Vec<_>>();
        invariant
            .linearize_at_frequency(&[9.0], 100.0)
            .expect("finite invariant frequency preparation");
        assert_eq!(invariant.frequency, 0.0);
        assert_eq!(
            invariant.linearized_partials().collect::<Vec<_>>(),
            initial_partials
        );

        let mut dependent =
            BehavioralCurrentSource::new("Bdependent".to_string(), 1, 0, "freq*v(n)")
                .expect("frequency-dependent source parses");
        dependent
            .bind_references(
                |name| (name == "n").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("frequency-dependent source binds");
        dependent
            .linearize_at(&[3.0])
            .expect("finite dependent linearization");
        dependent
            .linearize_at_frequency(&[3.0], 100.0)
            .expect("finite dependent frequency preparation");
        assert_eq!(dependent.frequency, 100.0);
        assert_eq!(
            dependent.linearized_partials().collect::<Vec<_>>(),
            vec![(0, 100.0)]
        );
    }

    #[test]
    fn power_analytic_derivative_matches_bytecode_and_finite_difference() {
        for (expression, point) in [
            ("v(n)**(1/3)", -8.0),
            ("pow(v(n),1/5)", -2.0),
            ("(-v(n))**(-1/3)", 8.0),
            ("v(n)**2.1", -2.5),
            ("v(n)**-3", -2.0),
        ] {
            let (analytic_value, analytic_derivative) = eval_node_derivative(expression, point);
            let bytecode_value = eval_node_vm(expression, point, ExpressionDialect::Xyce);
            assert_eq!(
                analytic_value, bytecode_value,
                "value mismatch for {expression}"
            );

            let step = 1.0e-6 * point.abs().max(1.0);
            let numerical_derivative =
                (eval_node_vm(expression, point + step, ExpressionDialect::Xyce)
                    - eval_node_vm(expression, point - step, ExpressionDialect::Xyce))
                    / (2.0 * step);
            let scale = analytic_derivative
                .abs()
                .max(numerical_derivative.abs())
                .max(1.0);
            assert!(
                (analytic_derivative - numerical_derivative).abs() <= 2.0e-9 * scale,
                "derivative mismatch for {expression} at {point}: analytic={analytic_derivative:e}, numerical={numerical_derivative:e}"
            );
        }
    }

    #[test]
    fn power_exponent_derivative_matches_finite_difference() {
        let expression = "2.5**v(n)";
        let point = 3.1;
        let (analytic_value, analytic_derivative) = eval_node_derivative(expression, point);
        assert_eq!(
            analytic_value,
            eval_node_vm(expression, point, ExpressionDialect::Xyce)
        );

        let step = 1.0e-6;
        let numerical_derivative =
            (eval_node_vm(expression, point + step, ExpressionDialect::Xyce)
                - eval_node_vm(expression, point - step, ExpressionDialect::Xyce))
                / (2.0 * step);
        assert!(
            (analytic_derivative - numerical_derivative).abs()
                <= 2.0e-9 * analytic_derivative.abs().max(1.0),
            "exponent derivative mismatch: analytic={analytic_derivative:e}, numerical={numerical_derivative:e}"
        );
    }

    #[test]
    fn xyce_analytic_boundary_normalizes_signed_nonfinite_value_and_derivative() {
        let positive = eval_node_derivative("0*exp(v(n))", 1000.0);
        assert_eq!(positive.0.abs(), 1.0e50);
        assert_eq!(positive.1.abs(), 1.0e50);
        let negative = eval_node_derivative("-(0*exp(v(n)))", 1000.0);
        assert_eq!(negative, (-positive.0, -positive.1));

        let (value, derivative) =
            eval_node_derivative_with_dialect("0*exp(v(n))", 1000.0, ExpressionDialect::Ngspice);
        assert!(value.is_nan());
        assert!(derivative.is_nan());
    }

    #[test]
    fn xyce_zero_base_power_has_zero_analytic_derivative_for_every_exponent_domain() {
        for expression in [
            "v(n)**-1",
            "v(n)**0.5",
            "v(n)**0",
            "pow(v(n),-1)",
            "0**v(n)",
        ] {
            let node_value = if expression == "0**v(n)" { -1.0 } else { 0.0 };
            let (value, derivative) = eval_node_derivative(expression, node_value);
            assert_eq!(derivative, 0.0, "zero-base slope changed for {expression}");
            assert_eq!(
                value,
                eval_node_vm(expression, node_value, ExpressionDialect::Xyce),
                "VM and analytic value differ for {expression}"
            );
        }

        assert_eq!(eval_node_derivative("v(n)**-1", 0.0).0, 1.0e50);
        assert_eq!(eval_node_derivative("v(n)**0.5", 0.0).0, 0.0);
        assert_eq!(eval_node_derivative("v(n)**0", 0.0).0, 1.0);
    }

    #[test]
    fn analytic_derivative_keeps_ustep_boundary_value_and_zero_slope() {
        assert_eq!(eval_const_derivative("stp(0)"), (0.0, 0.0));
        assert_eq!(eval_const_derivative("u(-1)"), (0.0, 0.0));
        assert_eq!(eval_const_derivative("u(0)"), (0.5, 0.0));
        assert_eq!(eval_const_derivative("u(1e-15)"), (1.0, 0.0));
        assert_eq!(eval_const_derivative("ustep(0)"), (0.5, 0.0));
    }

    #[test]
    fn analytic_derivative_supports_modulo_operator() {
        let (value, derivative) = eval_node_derivative("v(n)%2", 5.25);
        assert_eq!(value, 1.25);
        assert_eq!(derivative, 1.0);
    }

    #[test]
    fn analytic_derivative_distinguishes_int_from_floor_for_negative_values() {
        let (integer, integer_derivative) = eval_node_derivative("int(v(n))", -1.75);
        let (floor, floor_derivative) = eval_node_derivative("floor(v(n))", -1.75);

        assert_eq!(integer, -1.0);
        assert_eq!(floor, -2.0);
        assert_eq!(integer_derivative, 0.0);
        assert_eq!(floor_derivative, 0.0);
    }

    #[test]
    fn periodic_time_table_breakpoints_repeat_knots() {
        let ast =
            parse_expression_strict("table(time%120n,0,0,60n,3.3,100n,0)").expect("parse table");
        let ast = resolve_file_lookup_functions_with_limits(
            ast,
            None,
            crate::resource::ResourceLimits::default(),
        )
        .expect("constant inline table resolves");
        let breakpoints = expression_transient_breakpoints(&ast, 200.0e-9);

        for expected in [0.0, 60.0e-9, 100.0e-9, 120.0e-9, 180.0e-9] {
            assert!(
                breakpoints
                    .iter()
                    .any(|actual| (*actual - expected).abs() < 1.0e-18),
                "missing breakpoint {expected:e}; got {breakpoints:?}"
            );
        }
    }

    #[test]
    fn inline_lookup_jacobians_follow_xyce_and_voltage_inputs_add_no_time_knots() {
        let mut akima = BehavioralVoltageSource::new(
            "Bakima".to_string(),
            1,
            0,
            1,
            "akima(v(a),1,4,0.5,2.25,0,1)",
        )
        .expect("inline Akima source resolves");
        akima.set_expression_dialect(ExpressionDialect::Xyce);
        akima
            .bind_references(
                |name| name.eq_ignore_ascii_case("a").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("Akima input binds");
        akima
            .linearize_at(&[0.3])
            .expect("finite Akima linearization");
        let (_, derivative) = akima
            .linearized_partials()
            .next()
            .expect("Akima source has one node partial");
        assert!((derivative - 2.6).abs() < 2.0e-14, "{derivative}");
        assert!(expression_transient_breakpoints(&akima.ast, 1.0).is_empty());

        let step = 1.0e-6;
        let mut vm = Vm::new();
        let upper = vm.execute(
            &akima.program,
            &Context::dc(&[0.3 + step], &[]).with_expression_dialect(ExpressionDialect::Xyce),
        );
        let lower = vm.execute(
            &akima.program,
            &Context::dc(&[0.3 - step], &[]).with_expression_dialect(ExpressionDialect::Xyce),
        );
        let numerical = (upper - lower) / (2.0 * step);
        assert!((derivative - numerical).abs() < 2.0e-9, "{numerical}");

        let mut table = BehavioralVoltageSource::new(
            "Btable".to_string(),
            1,
            0,
            1,
            "table(v(a),1,3,0.5,2,0,1)",
        )
        .expect("inline table source resolves");
        table.set_expression_dialect(ExpressionDialect::Xyce);
        table
            .bind_references(
                |name| name.eq_ignore_ascii_case("a").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("table input binds");
        table
            .linearize_at(&[0.1])
            .expect("finite table linearization");
        let (_, derivative) = table
            .linearized_partials()
            .next()
            .expect("table source has one node partial");
        assert!((derivative - 0.8).abs() < 2.0e-14, "{derivative}");
        assert!(expression_transient_breakpoints(&table.ast, 1.0).is_empty());
    }

    #[test]
    fn xyce_barycentric_knot_derivative_does_not_poison_an_inactive_direction() {
        let dir = unique_temp_dir("behavioral-barycentric-inactive-direction");
        std::fs::create_dir_all(&dir).expect("create temp table directory");
        std::fs::write(dir.join("curve.dat"), "0 1\n1 2\n2 5\n")
            .expect("write barycentric table data");
        let deck_path = dir.join("deck.cir");

        let mut source = BehavioralVoltageSource::new_with_source_path(
            "Bbli".to_string(),
            1,
            0,
            1,
            "bli(\"curve.dat\") + 0*v(a)",
            Some(&deck_path),
        )
        .expect("barycentric source resolves");
        source.set_expression_dialect(ExpressionDialect::Xyce);
        source
            .bind_references(
                |name| name.eq_ignore_ascii_case("a").then_some(1),
                |_| BehavioralBranchResolution::MissingDevice,
            )
            .expect("inactive voltage reference binds");

        source
            .linearize_at(&[7.0])
            .expect("finite file lookup linearization");
        let (_, derivative) = source
            .linearized_partials()
            .next()
            .expect("source retains its inactive node partial");
        assert_eq!(derivative.to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn file_table_voltage_source_excludes_output_from_generic_voltage_lte() {
        let dir = unique_temp_dir("behavioral-file-table-lte");
        std::fs::create_dir_all(&dir).expect("create temp table directory");
        std::fs::write(dir.join("wave.dat"), "0 0\n1e-6 1\n").expect("write table data");
        let deck_path = dir.join("deck.cir");

        let source = BehavioralVoltageSource::new_with_source_path(
            "B1".to_string(),
            1,
            0,
            1,
            "tablefile(\"wave.dat\")",
            Some(&deck_path),
        )
        .expect("file table behavioral voltage source parses");

        assert!(source.excludes_output_from_transient_voltage_lte());
        assert!(!source.is_solution_dependent());
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("rspice-{label}-{unique}"))
    }

    fn eval_const_derivative(expression: &str) -> (Value, Value) {
        let ast = parse_expression_strict(expression)
            .unwrap_or_else(|err| panic!("parse `{expression}` failed: {err}"));
        let program = compile(&ast);
        let context = BehavioralDerivativeContext {
            program: &program,
            node_values: &[],
            branch_values: &[],
            time: 0.0,
            frequency: 0.0,
            temperature: 27.0,
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
            logarithm_domain: LogarithmDomain::Ieee,
            target: DerivativeTarget::Node(0),
        };
        eval_behavioral_expr_with_derivative(&ast, &context)
            .map(|(value, derivative)| (value, derivative.binary64()))
            .unwrap_or_else(|| panic!("analytic derivative for `{expression}` failed"))
    }

    #[test]
    fn vcvs_initial_source_derivatives_follow_implicit_waveform_defaults_and_corners() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, time, expected) in [
                ("2*spice_sin(0,1,1)", 0.0, 2.0 * std::f64::consts::TAU),
                ("sin(2*pi*time)^1", 0.0, std::f64::consts::TAU),
                (
                    "if(sin(2*pi*time)<=0,2*sin(2*pi*time),sin(2*pi*time))",
                    0.0,
                    std::f64::consts::TAU,
                ),
                ("abs(-sin(2*pi*time))", 0.0, std::f64::consts::TAU),
                (
                    "min(sin(2*pi*time),-sin(2*pi*time))",
                    0.0,
                    -std::f64::consts::TAU,
                ),
                (
                    "max(sin(2*pi*time),2*sin(2*pi*time))",
                    0.0,
                    2.0 * std::f64::consts::TAU,
                ),
                ("spice_pulse(0,3,0,1,2,1,5)", 0.0, 3.0),
                ("spice_pulse(0,3,0,1,2,1,5)", 1.0, 0.0),
                ("spice_pulse(0,3,0,1,2,1,5)", 2.0, -1.5),
                ("spice_pulse(0,3,0,1,2,1,5)", 5.0, 3.0),
                ("spice_exp(0,2,0.5,0.25,0.75,0.5)", 0.5, 8.0),
                (
                    "spice_exp(0,2,0.5,0.25,0.75,0.5)",
                    0.75,
                    8.0 * (-1.0_f64).exp() - 4.0,
                ),
                (
                    "spice_sffm(0,0.2,3,0.5,2)",
                    0.0,
                    0.8 * std::f64::consts::TAU,
                ),
            ] {
                let mut source =
                    BehavioralVoltageSource::new("B1".to_owned(), 1, 0, 1, expression).unwrap();
                source.expression_dialect = dialect;
                let actual = source.explicit_time_derivative(time).unwrap();
                assert!(
                    (actual - expected).abs() < 4e-13 * expected.abs().max(1.0),
                    "{expression} at {time}: {actual} vs {expected}"
                );
            }
            let mut source = BehavioralVoltageSource::new(
                "B1".to_owned(),
                1,
                0,
                1,
                "spice_pulse(0,1,0,0,1,1,3)",
            )
            .unwrap();
            source.expression_dialect = dialect;
            assert_eq!(source.explicit_time_derivative(0.0), None);
            for expression in [
                "if(sin(2*pi*time)>0,1,0)",
                "if(sin(2*pi*time)^2>0,time,0)",
                // Newton slopes cannot certify these outgoing derivatives.
                "floor(-sin(2*pi*time))",
                "ln(sin(2*pi*time)-1)",
                "sqrt(sin(2*pi*time)^2)",
                "table(sin(2*pi*time),0,0,1,1)",
                "if(!sin(2*pi*time),2*sin(2*pi*time),sin(2*pi*time))",
                "spice_sin(0,sin(2*pi*time)^2,1)",
                "exp(1000+sin(2*pi*time))",
            ] {
                let mut source =
                    BehavioralVoltageSource::new("B1".to_owned(), 1, 0, 1, expression).unwrap();
                source.expression_dialect = dialect;
                assert_eq!(source.explicit_time_derivative(0.0), None);
            }
        }
    }

    #[test]
    fn analytic_primitive_coefficients_preserve_finite_scaled_derivatives() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let log_slope = if dialect == ExpressionDialect::Xyce {
                1.0 / std::f64::consts::LN_10
            } else {
                1.0
            };
            for (expression, point, expected) in [
                ("asinh(1e200*v(in))", 1.0, 1.0),
                ("asinh(1e200*v(in))", -1.0, 1.0),
                ("asinh(v(in))", 0.0, 1.0),
                ("acosh(1e308*v(in))", 1.0, 1.0),
                ("acosh(v(in))", 2.0, 1.0 / 3.0_f64.sqrt()),
                ("log10(1e308*v(in))", 1.0, 1.0 / std::f64::consts::LN_10),
                ("log(1e308*v(in))", 1.0, log_slope),
            ] {
                let (_, actual) = eval_node_derivative_with_dialect(expression, point, dialect);
                assert!(
                    (actual / expected - 1.0).abs() < 3e-15,
                    "{dialect:?} {expression}: {actual:e}, expected {expected:e}"
                );
            }
        }
    }

    #[test]
    fn expression_directions_preserve_weighted_and_retained_parameter_derivatives() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, values, directions, expected_value, expected_derivative) in [
                (
                    "1+1e-8*v(p)+1e200*v(q)",
                    [0.0, 0.0],
                    [2.0.into(), (-1e-208).into()],
                    1.0,
                    1e-8,
                ),
                (
                    "1+1e-200*v(q)",
                    [0.0, 0.0],
                    [0.0.into(), Derivative::from(1e200) * 1e200],
                    1.0,
                    1e200,
                ),
                (
                    "if(v(p)>0,v(q)*v(q),v(q))",
                    [-1.0, 3.0],
                    [0.0.into(), 2.0.into()],
                    3.0,
                    2.0,
                ),
                (
                    "if(v(p)>0,v(q)*v(q),v(q))",
                    [1.0, 3.0],
                    [0.0.into(), 2.0.into()],
                    9.0,
                    12.0,
                ),
            ] {
                let ast = crate::expr::parse_expression_strict(expression).unwrap();
                let program = compile(&ast);
                let mut inputs = vec![0.0; program.node_map.len()];
                let mut incoming = vec![0.0.into(); inputs.len()];
                for (name, index) in &program.node_map {
                    let parameter = if name.eq_ignore_ascii_case("p") { 0 } else { 1 };
                    inputs[*index] = values[parameter];
                    incoming[*index] = directions[parameter];
                }
                let (value, derivative) = compiled_expression_node_direction(
                    &ast,
                    &program,
                    &inputs,
                    &incoming,
                    BehavioralEnvironment {
                        time: 0.0,
                        frequency: 0.0,
                        temperature: 27.0,
                        gmin: crate::constants::GMIN,
                        expression_dialect: dialect,
                        logarithm_domain: LogarithmDomain::Guarded,
                    },
                )
                .unwrap();
                assert_eq!(value, expected_value, "{dialect:?} {expression}");
                assert!(
                    (derivative.binary64() / expected_derivative - 1.0).abs() < 2e-15,
                    "{dialect:?} {expression}: {:?}, expected {expected_derivative}",
                    derivative
                );
            }
        }
    }

    #[test]
    fn ddx_user_functions_preserve_formal_scope_and_lazy_branches() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let mut parameters = crate::netlist::expr::ParamContext::new();
            parameters.set_expression_dialect(dialect);
            parameters.set("P", 4.0);
            parameters.set("Q", 3.0);
            parameters.define_function("INNER", vec!["P".to_owned()], "P+Q");
            parameters.define_function("OUTER", vec!["Q".to_owned()], "INNER(Q)+P");
            parameters.define_function("LAZY", vec!["X".to_owned()], "IF(X>0,X*X,MISSING)");
            let targets = vec!["p".to_owned()];
            for (source, expected) in [
                ("OUTER(2*P)", 3.0),
                ("OUTER(2)", 1.0),
                ("LAZY(P)", 8.0),
                ("IF(P>0,0,MISSING)", 0.0),
            ] {
                let actual =
                    evaluate_parameter_directional_derivative(source, &parameters, &targets)
                        .unwrap_or_else(|error| panic!("{dialect:?} {source}: {error}"));
                assert_eq!(actual, expected, "{dialect:?} {source}");
            }
            let error =
                evaluate_parameter_directional_derivative("INNER(2)", &parameters, &targets)
                    .unwrap_err();
            assert!(
                error.contains("absent"),
                "formal P is not a root target: {error}"
            );
            parameters.set_complex("Q", crate::ComplexValue::new(3.0, 1e-30));
            assert!(
                evaluate_parameter_directional_derivative("P*Q", &parameters, &targets)
                    .unwrap_err()
                    .contains("real-valued")
            );
        }
    }

    #[test]
    fn ddx_prepared_traversal_preserves_scalar_kernel_semantics() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let mut parameters = crate::netlist::expr::ParamContext::new();
            parameters.set_expression_dialect(dialect);
            let targets = vec!["p".to_owned()];
            for (source, point) in [
                ("1+1e-8*v(p)", 0.0),
                ("log(v(p))+ln(v(p))", 1e-50),
                ("tanh(21+v(p))", 0.0),
                ("sqrt(v(p))", -1.0),
                ("min(v(p),2)+max(-v(p),-3)", 1.0),
                ("table(v(p),0,0,2,3,4,9)", 3.0),
                ("if(v(p)>0,exp(v(p)),pow(v(p),2))", -2.0),
                ("round(v(p))+sign(v(p),-1)", 2.5),
            ] {
                parameters.set("P", point);
                let ast = crate::expr::parse_expression_strict(source).unwrap();
                let program = compile(&ast);
                let (_, expected) = compiled_expression_node_direction(
                    &ast,
                    &program,
                    &[point],
                    &[1.0.into()],
                    BehavioralEnvironment {
                        time: 0.0,
                        frequency: 0.0,
                        temperature: 27.0,
                        gmin: crate::constants::GMIN,
                        expression_dialect: dialect,
                        logarithm_domain: LogarithmDomain::Guarded,
                    },
                )
                .unwrap();
                let actual = evaluate_parameter_directional_derivative(
                    &source.replace("v(p)", "p"),
                    &parameters,
                    &targets,
                )
                .unwrap();
                assert_eq!(
                    actual,
                    normalize_expression_boundary(expected.binary64(), dialect),
                    "{dialect:?} {source} at {point}",
                );
            }
        }
    }

    #[test]
    fn ddx_aliases_share_one_parameter_direction() {
        let mut parameters = crate::netlist::ParamContext::new();
        parameters.set_expression_dialect(ExpressionDialect::Xyce);
        parameters.set("a", 0.0);
        parameters.set("b", 0.0);
        let targets = ["a".to_owned(), "B".to_owned()];
        let expression = "1+1e-8*(a+b)";
        let derivative =
            evaluate_parameter_directional_derivative(expression, &parameters, &targets).unwrap();
        assert!((derivative / 2e-8 - 1.0).abs() < 2e-15);
        parameters.set("b", 1.0);
        assert!(
            evaluate_parameter_directional_derivative(expression, &parameters, &targets)
                .unwrap_err()
                .contains("different values")
        );
    }

    #[test]
    fn tanh_analytic_derivative_preserves_saturation_tails() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for point in [
                0.0_f64, 1.0, -1.0, 19.0, -19.0, 20.0, -20.0, 21.0, -21.0, 400.0, -400.0,
            ] {
                let expression = format!("tanh({point}+1e300*v(in))");
                let (_, actual) = eval_node_derivative_with_dialect(&expression, 0.0, dialect);
                let expected = if dialect == ExpressionDialect::Xyce && point.abs() > 20.0 {
                    0.0
                } else {
                    (1e300 / point.cosh()) / point.cosh()
                };
                if expected == 0.0 {
                    assert_eq!(actual, 0.0, "{dialect:?} {expression}");
                } else {
                    assert!(
                        (actual / expected - 1.0).abs() < 5e-15,
                        "{dialect:?} {expression}: {actual:e}, expected {expected:e}"
                    );
                }
            }
            for point in [-1000.0, 1000.0] {
                let expression =
                    format!("tanh({point}+1e200*(1e200*(1e200*(1e200*(1e200*v(in))))))");
                let (_, actual) = eval_node_derivative_with_dialect(&expression, 0.0, dialect);
                if dialect == ExpressionDialect::Xyce {
                    assert_eq!(actual, 0.0);
                } else {
                    // cosh(1000) = 2*cosh(500)^2-1; the -1 is negligible
                    // here. This reference keeps every intermediate finite.
                    let ratio = 1e250 / 500.0_f64.cosh();
                    let expected = (ratio * ratio).powi(2) / 4.0;
                    assert!(
                        (actual / expected - 1.0).abs() < 5e-15,
                        "{expression}: {actual:e}, expected {expected:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn analytic_power_coefficients_preserve_finite_scaled_derivatives() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, expected) in [
                ("pow(1e-300*v(in),-0.03)*1e-9", -0.03),
                ("pow(-1e-200*v(in),2)*1e200", 2e-200),
                ("(-1e-200*v(in))^2*1e200", 2e-200),
                ("pwrs(-1e-200*v(in),2)*1e200", -2e-200),
                (
                    "pwr(-1e-200*v(in),2)*1e200",
                    if dialect == ExpressionDialect::Xyce {
                        2e-200
                    } else {
                        -2e-200
                    },
                ),
            ] {
                let (_, actual) = eval_node_derivative_with_dialect(expression, 1.0, dialect);
                assert!(
                    (actual / expected - 1.0).abs() < 3e-15,
                    "{dialect:?} {expression}: {actual:e}, expected {expected:e}"
                );
            }
            for expression in ["v(in)^0", "pow(v(in),0)"] {
                assert_eq!(
                    eval_node_derivative_with_dialect(expression, 0.0, dialect),
                    (1.0, 0.0)
                );
            }
        }
    }

    #[test]
    fn analytic_derivatives_retain_intermediate_exponents() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, point, expected) in [
                ("1e-200*(1e200*(1e200*v(in)))", 0.0, 1e200),
                ("1e200*(1e-200*(1e-200*v(in)))", 0.0, 1e-200),
                ("(1e308*v(in)+1e308*v(in))*1e-308", 0.0, 2.0),
                ("((1e200*v(in))/1e-200)*1e-200", 0.0, 1e200),
                ("atan(1e200*(1e200*v(in)))*1e-200", 0.0, 1e200),
                ("pow(1e200*v(in),2)*1e-200", 1e-50, 2e150),
                (
                    "exp(709*v(in))*1e-307",
                    1.0,
                    (709.0_f64.exp() * 1e-307) * 709.0,
                ),
                (
                    "sqrt(5e-324*v(in))*1e162",
                    1.0,
                    Value::from_bits(1).sqrt() * 1e162 * 0.5,
                ),
            ] {
                let (_, actual) = eval_node_derivative_with_dialect(expression, point, dialect);
                assert!(
                    (actual / expected - 1.0).abs() < 3e-15,
                    "{dialect:?} {expression}: {actual:e}, expected {expected:e}"
                );
            }
        }
    }

    #[test]
    fn analytic_derivatives_preserve_finite_ratios_across_extreme_scales() {
        let mut failures = Vec::new();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, expected) in [
                ("v(in)/1e200", 1e-200_f64),
                ("v(in)/1e-200", 1e200),
                ("(1e-200*v(in))/1e-200", 1.0),
                ("(1e200*v(in))/(1e200*v(in))", 0.0),
                ("atan2(1e200*v(in),1e200)", 0.5),
                ("atan2(1e-200*v(in),1e-200)", 0.5),
                ("atan(1e200*v(in))", 1e-200),
            ] {
                let (_, actual) = eval_node_derivative_with_dialect(expression, 1.0, dialect);
                let accurate = if expected == 0.0 {
                    actual == 0.0
                } else {
                    (actual / expected - 1.0).abs() < 2e-15
                };
                if !accurate {
                    failures.push(format!(
                        "{dialect:?} {expression}: {actual}, expected {expected}"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn eval_node_derivative(expression: &str, node_value: Value) -> (Value, Value) {
        eval_node_derivative_with_dialect(expression, node_value, ExpressionDialect::Xyce)
    }

    fn eval_node_derivative_with_dialect(
        expression: &str,
        node_value: Value,
        expression_dialect: ExpressionDialect,
    ) -> (Value, Value) {
        let ast = parse_expression_strict(expression)
            .unwrap_or_else(|err| panic!("parse `{expression}` failed: {err}"));
        let program = compile(&ast);
        let context = BehavioralDerivativeContext {
            program: &program,
            node_values: &[node_value],
            branch_values: &[],
            time: 0.0,
            frequency: 0.0,
            temperature: 27.0,
            gmin: crate::constants::GMIN,
            expression_dialect,
            logarithm_domain: LogarithmDomain::Ieee,
            target: DerivativeTarget::Node(0),
        };
        eval_behavioral_expr_with_derivative_at_boundary(&ast, &context)
            .unwrap_or_else(|| panic!("analytic derivative for `{expression}` failed"))
    }

    fn eval_node_vm(expression: &str, node_value: Value, dialect: ExpressionDialect) -> Value {
        let ast = parse_expression_strict(expression)
            .unwrap_or_else(|err| panic!("parse `{expression}` failed: {err}"));
        let program = compile(&ast);
        Vm::new().execute(
            &program,
            &Context::dc(&[node_value], &[]).with_expression_dialect(dialect),
        )
    }

    #[test]
    fn xyce_sign_and_limit_match_between_vm_and_analytic_derivatives() {
        for (expression, expected_value, expected_derivative) in [
            ("sign(V(n),2)", 3.0, -1.0),
            ("sign(V(n),-2)", -3.0, 1.0),
            ("sign(V(n),0)", 0.0, 0.0),
            ("limit(V(n),0.5)", -3.0, 1.0),
            ("limit(V(n),0,2)", 0.0, 0.0),
        ] {
            assert_eq!(
                eval_node_vm(expression, -3.0, ExpressionDialect::Xyce),
                expected_value,
                "VM value for {expression}"
            );
            assert_eq!(
                eval_node_derivative(expression, -3.0),
                (expected_value, expected_derivative),
                "analytic value/derivative for {expression}"
            );
        }

        assert_eq!(
            eval_node_derivative("sign(V(n),2)", 0.0),
            (0.0, 1.0),
            "Xyce SIGN uses the nonnegative derivative branch at zero"
        );
        assert_eq!(
            eval_node_derivative("limit(V(n),2,0)", 1.0),
            (2.0, 0.0),
            "reversed LIMIT bounds preserve Xyce's ordered first branch"
        );
    }

    #[test]
    fn signed_magnitude_zero_branch_matches_between_vm_and_analytic_evaluation() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            assert_eq!(eval_node_vm("pwrs(0*V(n),0)", 3.0, dialect), 1.0);
            assert_eq!(
                eval_node_derivative_with_dialect("pwrs(0*V(n),0)", 3.0, dialect),
                (1.0, 0.0)
            );
        }
        assert_eq!(
            eval_node_derivative_with_dialect("pwr(0*V(n),0)", 3.0, ExpressionDialect::Ngspice,),
            (1.0, 0.0)
        );
    }
}
