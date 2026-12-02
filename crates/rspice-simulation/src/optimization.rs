//! Bounded optimization over a caller-provided circuit evaluator.
//!
//! The caller retains circuit preparation and execution authority. Search
//! owns candidate selection, resource limits, cancellation, and result history.

pub mod candidates;
mod search;
use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted, poll_periodically};
use rspice_core::{Value, abort_signal::AbortSignal};
use rspice_results::optimization::OptimizationScore;
use rspice_simulation_contract::mc_statistics::is_parameter_name;
use rspice_simulation_contract::optimization_search::{
    OptimizationVariableDomain, OptimizerAlgo, OptimizerConfig,
};
use search::{DesignVar, OptimizerEngine};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

// The goal, algorithm and variable a run is configured with are the
// contract's own: a search runs exactly what the analysis declared.
pub use rspice_simulation_contract::analysis_spec::OptimizationVariable;
pub use rspice_simulation_contract::optimization_draft::{
    OptimizationAlgorithmMode, OptimizationGoalMode,
};
use rspice_simulation_contract::optimization_search::OptimizationSearchControls;

/// Optimization run configuration.
#[derive(Debug, Clone)]
pub struct OptimizationRunConfig {
    pub search: OptimizationSearchControls,
    /// Optimization variables.
    pub variables: Vec<OptimizationVariable>,
    /// Requested physical unit; blank keeps the producer value.
    pub objective_unit: String,
    /// Optional scalar operating-point expression; overrides the voltage objective.
    pub objective_expression: Option<String>,
    /// Objective node (V(node,ref)) when no expression is configured.
    pub objective_node: String,
    /// Objective reference node.
    pub objective_ref: String,
    /// Goal mode.
    pub goal: OptimizationGoalMode,
    /// Optional goal target value.
    pub target: Option<Value>,
    /// Algorithm selection.
    pub algorithm: OptimizationAlgorithmMode,
    /// Maximum iterations.
    pub max_iterations: usize,
    /// Cost tolerance.
    pub cost_tolerance: Value,
    /// Finite difference relative step.
    pub fd_step: Value,
    /// Initial step size.
    pub initial_step: Value,
    /// Minimum step size.
    pub min_step: Value,
}

impl Default for OptimizationRunConfig {
    fn default() -> Self {
        Self {
            search: OptimizationSearchControls::default(),
            variables: vec![OptimizationVariable {
                name: "RLOAD".to_string(),
                min: 500.0,
                max: 5000.0,
                initial: 1000.0,
            }],
            objective_unit: String::new(),
            objective_expression: None,
            objective_node: "out".to_string(),
            objective_ref: "0".to_string(),
            goal: OptimizationGoalMode::Target,
            target: Some(1.2),
            algorithm: OptimizationAlgorithmMode::PatternSearch,
            max_iterations: 120,
            cost_tolerance: 1e-8,
            fd_step: 1e-4,
            initial_step: 0.1,
            min_step: 1e-8,
        }
    }
}

impl OptimizationRunConfig {
    pub fn operating_point_objective_unit(&self) -> rspice_core::analysis::MeasurementUnit {
        self.objective_expression.as_ref().map_or_else(
            || rspice_core::analysis::MeasurementUnit::Known("V".into()),
            |expression| rspice_core::analysis::expression_unit(expression, &HashMap::new()),
        )
    }

    pub fn objective_observations(
        &self,
        name: &str,
        value: f64,
        cost: f64,
    ) -> Vec<rspice_results::optimization::OptimizationObjectiveObservation> {
        if self.objective_unit.trim().is_empty() {
            return Vec::new();
        }
        use rspice_results::optimization::{
            OptimizationObjectiveGoal as Goal, OptimizationObjectiveObservation,
            OptimizationObjectiveTerm,
        };
        vec![OptimizationObjectiveObservation {
            objective: OptimizationObjectiveTerm {
                measurement: name.into(),
                unit: self.objective_unit.clone(),
                goal: match self.goal {
                    OptimizationGoalMode::Minimize => Goal::Minimize,
                    OptimizationGoalMode::Maximize => Goal::Maximize,
                    OptimizationGoalMode::Target => Goal::Target,
                },
                target: self.target,
                scale: 1.0,
                weight: 1.0,
            },
            value,
            contribution: cost,
        }]
    }

    pub fn validate(&self) -> Result<(), String> {
        self.search.validate()?;
        rspice_results::optimization::validate_requested_unit(&self.objective_unit)?;
        if self.variables.is_empty() {
            return Err("Optimization requires at least one variable".to_string());
        }
        if let Some(expression) = &self.objective_expression {
            rspice_simulation_contract::optimization_expression::validate_optimization_expression(
                expression,
            )?;
        } else {
            if self.objective_node.trim().is_empty() {
                return Err("Optimization objective_node must not be empty".to_string());
            }
            if self.objective_ref.trim().is_empty() {
                return Err("Optimization objective_ref must not be empty".to_string());
            }
            if self
                .objective_node
                .eq_ignore_ascii_case(&self.objective_ref)
            {
                return Err("Optimization objective_node and objective_ref must differ".to_string());
            }
        }
        if self.max_iterations == 0 {
            return Err("Optimization max_iterations must be > 0".to_string());
        }
        if !self.cost_tolerance.is_finite() || self.cost_tolerance <= 0.0 {
            return Err("Optimization cost_tolerance must be finite and > 0".to_string());
        }
        if !self.fd_step.is_finite() || self.fd_step <= 0.0 {
            return Err("Optimization fd_step must be finite and > 0".to_string());
        }
        if !self.initial_step.is_finite() || self.initial_step <= 0.0 {
            return Err("Optimization initial_step must be finite and > 0".to_string());
        }
        if !self.min_step.is_finite() || self.min_step <= 0.0 {
            return Err("Optimization min_step must be finite and > 0".to_string());
        }
        if self.min_step > self.initial_step {
            return Err("Optimization min_step must be <= initial_step".to_string());
        }
        if self.goal == OptimizationGoalMode::Target {
            if self.target.is_none() || self.target.is_some_and(|v| !v.is_finite()) {
                return Err("Optimization target goal requires a finite target value".to_string());
            }
        } else if self.target.is_some_and(|v| !v.is_finite()) {
            return Err("Optimization target must be finite when provided".to_string());
        }

        let mut seen = HashSet::new();
        for var in &self.variables {
            if !is_parameter_name(&var.name) {
                return Err(format!(
                    "Invalid optimization variable name '{}': expected [A-Za-z_][A-Za-z0-9_]*",
                    var.name
                ));
            }
            if !var.min.is_finite() || !var.max.is_finite() || !var.initial.is_finite() {
                return Err(format!(
                    "Optimization variable '{}' bounds/initial must be finite",
                    var.name
                ));
            }
            if var.max <= var.min {
                return Err(format!(
                    "Optimization variable '{}' requires max > min",
                    var.name
                ));
            }
            if var.initial < var.min || var.initial > var.max {
                return Err(format!(
                    "Optimization variable '{}' initial must be within [{}, {}]",
                    var.name, var.min, var.max
                ));
            }
            if !seen.insert(var.name.to_ascii_uppercase()) {
                return Err(format!(
                    "Optimization variable '{}' is defined more than once",
                    var.name
                ));
            }
        }
        self.search.validate_domains(
            self.variables.iter().map(|variable| {
                (
                    variable.name.as_str(),
                    variable.min,
                    variable.max,
                    variable.initial,
                )
            }),
            self.algorithm == OptimizationAlgorithmMode::GradientDescent,
        )?;
        Ok(())
    }
}

/// One evaluated cost and its optional per-objective evidence.
pub struct OptimizationEvaluation {
    pub cost: Value,
    pub objectives: Vec<rspice_results::optimization::OptimizationObjectiveObservation>,
    pub constraints: Vec<rspice_results::optimization::OptimizationConstraintObservation>,
    /// d cost / d variable in each variable's physical unit, in configuration
    /// order, when the search asked for it. `None` marks a variable the
    /// evaluator has no exact derivative for; the search differentiates it by
    /// finite differences. Empty when no gradient was asked for or none exists.
    pub gradient: Vec<Option<Value>>,
}

/// One objective value and, when the search asked for it, its derivatives.
pub struct ObjectiveSample {
    pub value: Value,
    /// d value / d variable, with the meaning of
    /// [`OptimizationEvaluation::gradient`].
    pub gradient: Vec<Option<Value>>,
}

/// Optimization output data.
#[derive(Debug, Clone)]
pub struct OptimizationData {
    /// Values and weighted contributions at the exact best candidate.
    pub best_objectives: Vec<rspice_results::optimization::OptimizationObjectiveObservation>,
    pub best_constraints: Vec<rspice_results::optimization::OptimizationConstraintObservation>,
    /// Iteration axis points.
    pub iterations: Vec<Value>,
    /// Cost history.
    pub costs: Vec<Value>,
    /// Variable traces by name.
    pub variable_traces: HashMap<String, Vec<Value>>,
    /// Each goal's measured value at every recorded iteration, in the
    /// objectives' order. Empty when the search scored a single expression,
    /// or when its goals were not measured alike at every iteration.
    pub goal_traces: Vec<GoalTrace>,
    /// Best cost reached.
    pub best_cost: Value,
    /// Best variable values.
    pub best_variables: HashMap<String, Value>,
    /// Whether convergence criterion was met.
    pub converged: bool,
}

/// One goal's history: what its measurement read at each recorded iteration.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalTrace {
    /// The measurement the goal reads.
    pub measurement: String,
    /// The measurement's unit; blank where the producer states none.
    pub unit: String,
    /// One value per recorded iteration.
    pub values: Vec<Value>,
}

/// Search a caller-provided configured analysis while retaining the standard
/// algorithms, histories, stopping rules and failure handling.
pub fn run_optimization_with_evaluator<F>(
    config: &OptimizationRunConfig,
    limits: rspice_core::ResourceLimits,
    abort: &dyn AbortSignal,
    mut evaluate: F,
) -> ServiceRunResult<OptimizationData>
where
    F: FnMut(&HashMap<String, Value>) -> ServiceRunResult<Value>,
{
    run_optimization_with_gradient_evaluator(config, limits, abort, |variables, _| {
        Ok(ObjectiveSample {
            value: evaluate(variables)?,
            gradient: Vec::new(),
        })
    })
}

/// [`run_optimization_with_evaluator`] for an evaluator that can also take
/// the objective's derivatives. The search passes `true` when it wants them
/// with the value: gradient descent, at each iterate. Where an evaluator
/// returns a derivative, the search uses it in place of two finite-difference
/// evaluations; where it returns `None`, the search takes the finite
/// difference as it always has.
pub fn run_optimization_with_gradient_evaluator<F>(
    config: &OptimizationRunConfig,
    limits: rspice_core::ResourceLimits,
    abort: &dyn AbortSignal,
    mut evaluate: F,
) -> ServiceRunResult<OptimizationData>
where
    F: FnMut(&HashMap<String, Value>, bool) -> ServiceRunResult<ObjectiveSample>,
{
    ensure_not_aborted(abort)?;
    let mut limits = limits;
    if !config.objective_unit.trim().is_empty() {
        if limits.max_result_values < 5 {
            return Err(ServiceRunError::resource_limit(
                rspice_core::ResourceKind::ResultValues,
                5,
                limits.max_result_values,
            ));
        }
        limits.max_result_values -= 5;
    }
    let name = config
        .objective_expression
        .clone()
        .unwrap_or_else(|| format!("V({},{})", config.objective_node, config.objective_ref));
    run_optimization_with_cost_gradient_evaluator(
        config,
        limits,
        abort,
        optimizer_target_cost(config.goal),
        |variables, gradient| {
            let sample = evaluate(variables, gradient)?;
            let cost = objective_to_cost(sample.value, config.goal, config.target)?;
            let slope = objective_cost_slope(sample.value, config.goal, config.target);
            Ok(OptimizationEvaluation {
                cost,
                objectives: config.objective_observations(&name, sample.value, cost),
                constraints: Vec::new(),
                gradient: sample
                    .gradient
                    .into_iter()
                    .map(|derivative| derivative.map(|derivative| derivative * slope))
                    .collect(),
            })
        },
    )
}

/// Search an already combined cost without transforming or squaring it again.
pub fn run_optimization_with_cost_evaluator<F>(
    config: &OptimizationRunConfig,
    limits: rspice_core::ResourceLimits,
    abort: &dyn AbortSignal,
    target_cost: Option<Value>,
    mut evaluate: F,
) -> ServiceRunResult<OptimizationData>
where
    F: FnMut(&HashMap<String, Value>) -> ServiceRunResult<OptimizationEvaluation>,
{
    run_optimization_with_cost_gradient_evaluator(config, limits, abort, target_cost, |vars, _| {
        evaluate(vars)
    })
}

/// [`run_optimization_with_cost_evaluator`] for an evaluator that can also
/// return [`OptimizationEvaluation::gradient`] when the search passes `true`.
pub fn run_optimization_with_cost_gradient_evaluator<F>(
    config: &OptimizationRunConfig,
    limits: rspice_core::ResourceLimits,
    abort: &dyn AbortSignal,
    target_cost: Option<Value>,
    mut evaluate: F,
) -> ServiceRunResult<OptimizationData>
where
    F: FnMut(&HashMap<String, Value>, bool) -> ServiceRunResult<OptimizationEvaluation>,
{
    config.validate().map_err(ServiceRunError::Failure)?;
    ensure_not_aborted(abort)?;

    let retained = config
        .max_iterations
        .saturating_add(1)
        .saturating_mul(config.variables.len().saturating_add(2));
    if retained > limits.max_result_values {
        return Err(ServiceRunError::resource_limit(
            rspice_core::ResourceKind::ResultValues,
            retained,
            limits.max_result_values,
        ));
    }
    let history_len = config
        .max_iterations
        .checked_add(1)
        .filter(|count| *count <= isize::MAX as usize / std::mem::size_of::<Value>())
        .filter(|count| {
            count
                .checked_mul(config.variables.len().saturating_add(2))
                .is_some()
        })
        .ok_or_else(|| {
            ServiceRunError::Failure("Optimization history capacity cannot be represented".into())
        })?;
    let optimizer_config = OptimizerConfig {
        algorithm: match config.algorithm {
            OptimizationAlgorithmMode::GradientDescent => OptimizerAlgo::GradientDescent,
            OptimizationAlgorithmMode::PatternSearch => OptimizerAlgo::PatternSearch,
            OptimizationAlgorithmMode::SimulatedAnnealing => OptimizerAlgo::SimulatedAnnealing,
        },
        max_iterations: config.max_iterations,
        cost_tolerance: config.cost_tolerance,
        fd_step: config.fd_step,
        initial_step: config.initial_step,
        min_step: config.min_step,
        var_tolerance: config.search.var_tolerance,
        sa_initial_temp: config.search.sa_initial_temp,
        sa_cooling_rate: config.search.sa_cooling_rate,
        random_seed: config.search.random_seed,
    };

    let mut optimizer = OptimizerEngine::with_config(optimizer_config);
    let mut coordinates = Vec::with_capacity(config.variables.len());
    for (variable_index, var) in config.variables.iter().enumerate() {
        poll_periodically(abort, variable_index)?;
        let domain = config
            .search
            .variable_domains
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&var.name))
            .map(|(_, domain)| domain)
            .cloned()
            .unwrap_or_default();
        let mapping = domain
            .coordinates(var.min, var.max, var.initial)
            .map_err(ServiceRunError::Failure)?;
        optimizer.add_var(
            DesignVar::new(var.name.clone(), mapping.initial, mapping.min, mapping.max)
                .with_quantum(mapping.quantum()),
        );
        coordinates.push((var.name.clone(), mapping, domain));
    }
    let physical_vars = |vars: &HashMap<String, Value>| -> HashMap<String, Value> {
        coordinates
            .iter()
            .map(|(name, mapping, _)| (name.clone(), mapping.physical(vars[name])))
            .collect()
    };
    // The search moves coordinates; an evaluator differentiates with respect
    // to physical values. A linear coordinate is the value, a logarithmic one
    // its logarithm (d value / d coordinate = value), and a grid has no
    // derivative, which gradient descent never searches.
    let coordinate_gradient =
        |vars: &HashMap<String, Value>, physical: &[Option<Value>]| -> Vec<Option<Value>> {
            coordinates
                .iter()
                .enumerate()
                .map(|(index, (name, mapping, domain))| {
                    let derivative = physical.get(index).copied().flatten()?;
                    let scale = match domain {
                        OptimizationVariableDomain::Linear => 1.0,
                        OptimizationVariableDomain::Logarithmic => mapping.physical(vars[name]),
                        OptimizationVariableDomain::Quantized { .. }
                        | OptimizationVariableDomain::Discrete { .. } => return None,
                    };
                    Some(derivative * scale).filter(|value| value.is_finite())
                })
                .collect()
        };
    let mut variable_traces: HashMap<String, Vec<Value>> = HashMap::new();
    for (variable_index, var) in config.variables.iter().enumerate() {
        poll_periodically(abort, variable_index)?;
        variable_traces.insert(var.name.clone(), Vec::with_capacity(history_len));
    }
    let mut iterations = Vec::with_capacity(history_len);
    let mut costs = Vec::with_capacity(history_len);
    let mut goal_traces = Some(Vec::new());

    let evaluated_objectives = RefCell::new(Vec::new());
    let evaluated_constraints = RefCell::new(Vec::new());
    let eval_error: RefCell<Option<ServiceRunError>> = RefCell::new(None);
    let abort_seen = Cell::new(false);
    let fatal_error_seen = Cell::new(false);
    let mut evaluations = 0usize;
    // One evaluation of a candidate: its score and, when `want_gradient`,
    // the exact d cost / d coordinate the evaluator could take.
    let mut score = |vars: &HashMap<String, Value>,
                     want_gradient: bool|
     -> (OptimizationScore, Vec<Option<Value>>) {
        if abort_seen.get() || fatal_error_seen.get() {
            return (Value::INFINITY.into(), Vec::new());
        }
        let evaluation = if evaluations >= limits.max_batch_runs {
            Err(ServiceRunError::resource_limit(
                rspice_core::ResourceKind::BatchRuns,
                evaluations.saturating_add(1),
                limits.max_batch_runs,
            ))
        } else {
            evaluations += 1;
            evaluate(&physical_vars(vars), want_gradient).and_then(|evaluation| {
                if evaluation.cost.is_finite() {
                    let violation =
                        rspice_results::optimization::validate_optimization_constraints(
                            &evaluation.constraints,
                        )
                        .map_err(ServiceRunError::Failure)?;
                    *evaluated_objectives.borrow_mut() = evaluation.objectives;
                    *evaluated_constraints.borrow_mut() = evaluation.constraints;
                    let gradient = if want_gradient {
                        coordinate_gradient(vars, &evaluation.gradient)
                    } else {
                        Vec::new()
                    };
                    Ok((
                        OptimizationScore {
                            cost: evaluation.cost,
                            violation,
                        },
                        gradient,
                    ))
                } else {
                    Err(ServiceRunError::Failure(
                        "Optimization cost must be finite".into(),
                    ))
                }
            })
        };
        match evaluation {
            Ok(scored) => scored,
            Err(ServiceRunError::Aborted) => {
                abort_seen.set(true);
                (Value::INFINITY.into(), Vec::new())
            }
            Err(
                error @ (ServiceRunError::ResourceLimit(_) | ServiceRunError::ResourceFailure(_)),
            ) => {
                fatal_error_seen.set(true);
                *eval_error.borrow_mut() = Some(error);
                (Value::INFINITY.into(), Vec::new())
            }
            Err(
                error @ (ServiceRunError::Failure(_)
                | ServiceRunError::Staged { .. }
                | ServiceRunError::UnsupportedCapability(_)
                | ServiceRunError::Elaboration(_)),
            ) => {
                if eval_error.borrow().is_none() {
                    *eval_error.borrow_mut() = Some(error);
                }
                // A failed circuit or expression must never outrank a valid
                // finite objective, regardless of that objective's scale.
                (Value::INFINITY.into(), Vec::new())
            }
        }
    };

    let initial_vars = optimizer.current_vars();
    let initial_cost = score(&initial_vars, false).0;
    propagate_optimization_fatal_error(&fatal_error_seen, &eval_error)?;
    ensure_optimization_not_aborted(abort, &abort_seen)?;
    if !initial_cost.is_valid() {
        return Err(eval_error.borrow_mut().take().unwrap_or_else(|| {
            ServiceRunError::Failure(
                "Optimization requires a finite objective cost at the initial design".into(),
            )
        }));
    }
    record_goal_values(&mut goal_traces, true, &evaluated_objectives.borrow());
    let mut best_objectives = evaluated_objectives.take();
    let mut best_constraints = evaluated_constraints.take();
    let mut best_observed_score = initial_cost;
    optimizer.observe_candidate(&initial_vars, initial_cost);
    record_optimization_state(
        0.0,
        &physical_vars(&initial_vars),
        initial_cost.cost,
        &mut iterations,
        &mut costs,
        &mut variable_traces,
        abort,
    )?;

    while optimizer.current_iteration() < config.max_iterations
        && !optimizer.search_finished(target_cost)
    {
        ensure_optimization_not_aborted(abort, &abort_seen)?;
        if config.algorithm == OptimizationAlgorithmMode::GradientDescent {
            // The step would evaluate the iterate first anyway; evaluated
            // here, it carries whatever exact gradient the evaluator has.
            let current = optimizer.current_vars();
            let (current_score, gradient) = score(&current, true);
            optimizer.provide_current_point(current, current_score, gradient);
        }
        optimizer.step(&mut |vars: &HashMap<String, Value>| score(vars, false).0);
        propagate_optimization_fatal_error(&fatal_error_seen, &eval_error)?;
        ensure_optimization_not_aborted(abort, &abort_seen)?;
        let vars = optimizer.current_vars();
        let cost = score(&vars, false).0;
        propagate_optimization_fatal_error(&fatal_error_seen, &eval_error)?;
        ensure_optimization_not_aborted(abort, &abort_seen)?;
        // The last evaluation is this accepted iterate, not a gradient probe
        // or rejected line-search point. Retain components with the same
        // feasibility-first comparison as OptimizerEngine::observe_candidate.
        record_goal_values(&mut goal_traces, false, &evaluated_objectives.borrow());
        if cost.better_than(best_observed_score) {
            best_observed_score = cost;
            best_objectives = evaluated_objectives.take();
            best_constraints = evaluated_constraints.take();
        }
        record_optimization_state(
            optimizer.current_iteration() as Value,
            &physical_vars(&vars),
            cost.cost,
            &mut iterations,
            &mut costs,
            &mut variable_traces,
            abort,
        )?;
    }

    ensure_not_aborted(abort)?;
    let (best_vars, best_cost) = optimizer.best_result();
    Ok(OptimizationData {
        best_objectives,
        best_constraints,
        iterations,
        costs,
        variable_traces,
        goal_traces: goal_traces.unwrap_or_default(),
        best_cost,
        best_variables: physical_vars(best_vars),
        converged: optimizer.is_converged(target_cost),
    })
}

/// Append each goal's measured value at the iterate just recorded, or start
/// the histories at the first. A history whose goals differ between iterates,
/// or that read a non-finite value, is dropped whole rather than misaligned.
fn record_goal_values(
    goal_traces: &mut Option<Vec<GoalTrace>>,
    first: bool,
    observations: &[rspice_results::optimization::OptimizationObjectiveObservation],
) {
    let Some(traces) = goal_traces.as_mut() else {
        return;
    };
    let finite = observations
        .iter()
        .all(|observation| observation.value.is_finite());
    if first {
        *traces = observations
            .iter()
            .map(|observation| GoalTrace {
                measurement: observation.objective.measurement.clone(),
                unit: observation.objective.unit.clone(),
                values: vec![observation.value],
            })
            .collect();
    } else if traces.len() == observations.len()
        && traces
            .iter()
            .zip(observations)
            .all(|(trace, observation)| trace.measurement == observation.objective.measurement)
    {
        for (trace, observation) in traces.iter_mut().zip(observations) {
            trace.values.push(observation.value);
        }
    } else {
        *goal_traces = None;
        return;
    }
    if !finite {
        *goal_traces = None;
    }
}

fn propagate_optimization_fatal_error(
    fatal_error_seen: &Cell<bool>,
    eval_error: &RefCell<Option<ServiceRunError>>,
) -> ServiceRunResult<()> {
    if fatal_error_seen.get() {
        Err(eval_error
            .borrow_mut()
            .take()
            .expect("fatal optimization error must retain its typed cause"))
    } else {
        Ok(())
    }
}

fn ensure_optimization_not_aborted(
    abort: &dyn AbortSignal,
    abort_seen: &Cell<bool>,
) -> ServiceRunResult<()> {
    if abort_seen.get() {
        Err(ServiceRunError::Aborted)
    } else {
        ensure_not_aborted(abort)
    }
}

fn record_optimization_state(
    iteration: Value,
    vars: &HashMap<String, Value>,
    cost: Value,
    iterations: &mut Vec<Value>,
    costs: &mut Vec<Value>,
    variable_traces: &mut HashMap<String, Vec<Value>>,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<()> {
    ensure_not_aborted(abort)?;
    if !cost.is_finite() || vars.values().any(|value| !value.is_finite()) {
        return Err(ServiceRunError::Failure(
            "Optimization cannot record a non-finite accepted design or cost".into(),
        ));
    }
    iterations.push(iteration);
    costs.push(cost);
    for (trace_index, (name, trace)) in variable_traces.iter_mut().enumerate() {
        poll_periodically(abort, trace_index)?;
        let value = vars.get(name).copied().ok_or_else(|| {
            ServiceRunError::Failure(format!(
                "Optimization candidate is missing configured variable '{name}'"
            ))
        })?;
        trace.push(value);
    }
    ensure_not_aborted(abort)
}

pub fn objective_to_cost(
    objective: Value,
    goal: OptimizationGoalMode,
    target: Option<Value>,
) -> ServiceRunResult<Value> {
    let cost = match goal {
        OptimizationGoalMode::Minimize => objective,
        OptimizationGoalMode::Maximize => -objective,
        OptimizationGoalMode::Target => {
            let t = target.expect("validated target optimization must carry a target value");
            (objective - t).powi(2)
        }
    };
    if cost.is_finite() {
        Ok(cost)
    } else {
        Err(ServiceRunError::Failure(
            "Optimization objective cost is not finite; reduce the expression scale or change the target".into(),
        ))
    }
}

/// d cost / d objective of [`objective_to_cost`] at `objective`.
fn objective_cost_slope(
    objective: Value,
    goal: OptimizationGoalMode,
    target: Option<Value>,
) -> Value {
    match goal {
        OptimizationGoalMode::Minimize => 1.0,
        OptimizationGoalMode::Maximize => -1.0,
        OptimizationGoalMode::Target => {
            2.0 * (objective
                - target.expect("validated target optimization must carry a target value"))
        }
    }
}

fn optimizer_target_cost(goal: OptimizationGoalMode) -> Option<Value> {
    (goal == OptimizationGoalMode::Target).then_some(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_optimization_objectives_preserve_minimize_and_maximize_ordering() {
        assert_eq!(
            objective_to_cost(-2.0, OptimizationGoalMode::Minimize, None).unwrap(),
            -2.0
        );
        assert_eq!(
            objective_to_cost(-2.0, OptimizationGoalMode::Maximize, None).unwrap(),
            2.0
        );
        assert_eq!(
            objective_to_cost(2.0, OptimizationGoalMode::Maximize, None).unwrap(),
            -2.0
        );
        assert_eq!(
            objective_to_cost(2.0, OptimizationGoalMode::Target, Some(-1.0)).unwrap(),
            9.0
        );
    }

    #[test]
    fn initial_candidate_participates_in_best_result_and_pattern_search_does_not_fake_gradient_convergence()
     {
        let mut optimizer = OptimizerEngine::with_config(OptimizerConfig {
            algorithm: OptimizerAlgo::PatternSearch,
            ..OptimizerConfig::default()
        });
        optimizer.add_var(DesignVar::new("R", 1.0, 0.0, 2.0));
        let initial = optimizer.current_vars();
        optimizer.observe_candidate(&initial, -3.0);

        let (best, cost) = optimizer.best_result();
        assert_eq!(cost, -3.0);
        assert_eq!(best.get("R"), Some(&1.0));
        assert!(
            !optimizer.is_converged(None),
            "an uncomputed zero gradient must not stop derivative-free search"
        );
    }

    #[test]
    fn bounded_finite_difference_uses_the_realized_displacement() {
        let mut optimizer = OptimizerEngine::with_config(OptimizerConfig {
            fd_step: 0.1,
            ..OptimizerConfig::default()
        });
        optimizer.add_var(DesignVar::new("X", 0.0, 0.0, 10.0));
        let gradient = optimizer.compute_gradient(&mut |vars| vars["X"] * vars["X"]);

        assert_eq!(gradient, vec![1.0]);
    }

    #[test]
    fn a_provided_exact_gradient_replaces_only_its_own_finite_differences() {
        let cost =
            |vars: &HashMap<String, f64>| (vars["X"] - 0.3).powi(2) + (vars["Y"] - 0.6).powi(2);
        let step = |provided: Option<Vec<Option<f64>>>| {
            let mut optimizer = OptimizerEngine::with_config(OptimizerConfig {
                algorithm: OptimizerAlgo::GradientDescent,
                ..OptimizerConfig::default()
            });
            optimizer.add_var(DesignVar::new("X", 0.5, 0.0, 1.0));
            optimizer.add_var(DesignVar::new("Y", 0.5, 0.0, 1.0));
            if let Some(gradient) = provided {
                let current = optimizer.current_vars();
                let score = cost(&current);
                optimizer.provide_current_point(current, score, gradient);
            }
            let calls = Cell::new(0);
            let vars = optimizer.step(&mut |vars: &HashMap<String, f64>| {
                calls.set(calls.get() + 1);
                cost(vars)
            });
            (vars, calls.get())
        };
        // d cost / dX = 0.4 and d cost / dY = -0.2 at (0.5, 0.5). One line
        // search trial is accepted and the step evaluates its new point.
        let (fd, fd_calls) = step(None);
        let (exact, exact_calls) = step(Some(vec![Some(0.4), Some(-0.2)]));
        let (mixed, mixed_calls) = step(Some(vec![Some(0.4), None]));
        // The current point, two probes per variable, the trial, the new point.
        assert_eq!(fd_calls, 1 + 4 + 1 + 1);
        assert_eq!(exact_calls, 1 + 1);
        assert_eq!(mixed_calls, 2 + 1 + 1);
        for name in ["X", "Y"] {
            assert!(
                (exact[name] - fd[name]).abs() < 1e-9,
                "{name}: {exact:?} {fd:?}"
            );
            assert!(
                (mixed[name] - fd[name]).abs() < 1e-9,
                "{name}: {mixed:?} {fd:?}"
            );
        }
    }

    #[test]
    fn largest_finite_cost_is_a_valid_initial_candidate() {
        let mut optimizer = OptimizerEngine::new();
        optimizer.add_var(DesignVar::new("X", 0.5, 0.0, 1.0));
        let initial = optimizer.current_vars();
        optimizer.observe_candidate(&initial, f64::INFINITY);
        assert!(optimizer.best_result().0.is_empty());
        optimizer.observe_candidate(&initial, f64::MAX);
        assert_eq!(optimizer.best_result(), (&initial, f64::MAX));
    }

    #[test]
    fn feasibility_fallback_does_not_reuse_the_previous_gradient() {
        // A feasibility gradient at the old point cannot prove convergence
        // after a coordinate fallback moves into the feasible region.
        let mut optimizer = OptimizerEngine::with_config(OptimizerConfig {
            algorithm: OptimizerAlgo::GradientDescent,
            ..Default::default()
        });
        optimizer.add_var(DesignVar::new("X", 0.5, 0.0, 1.0));
        let mut score = |vars: &std::collections::HashMap<String, f64>| OptimizationScore {
            cost: (vars["X"] - 0.9).powi(2),
            violation: if vars["X"] < 0.6 { 1.0 } else { 0.0 },
        };
        let initial = optimizer.current_vars();
        optimizer.observe_candidate(&initial, score(&initial));
        optimizer.step(&mut score);
        assert_eq!(optimizer.best_score().violation, 0.0);
        assert!(!optimizer.is_converged(None));
    }
}

#[cfg(test)]
mod configured_search_limits {
    use super::*;
    use rspice_core::abort_signal::NoAbort;

    #[test]
    fn contextual_resource_failures_stop_optimization_without_another_candidate() {
        use rspice_simulation_contract::resource_failure::ResourceFailure;
        for failure in [
            ResourceFailure::DeviceLimit {
                instance: "X1:Q2".into(),
                resource: "transport_history_records".into(),
                requested: 11,
                limit: 10,
            },
            ResourceFailure::Allocation {
                object: "BJT phase-history growth".into(),
                bytes: 4096,
                detail: "allocator refused storage".into(),
            },
        ] {
            let calls = Cell::new(0);
            let error = run_optimization_with_evaluator(
                &OptimizationRunConfig::default(),
                rspice_core::ResourceLimits::default(),
                &NoAbort,
                |_| {
                    calls.set(calls.get() + 1);
                    Err(ServiceRunError::ResourceFailure(failure.clone()))
                },
            )
            .unwrap_err();
            assert_eq!(error, ServiceRunError::ResourceFailure(failure));
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn configured_optimization_bounds_history_and_candidate_evaluations() {
        let mut limits = rspice_core::ResourceLimits::default();
        limits.max_result_values = 256;
        let config = OptimizationRunConfig {
            max_iterations: usize::MAX,
            ..Default::default()
        };
        let calls = Cell::new(0);
        let error = run_optimization_with_evaluator(&config, limits, &NoAbort, |_| {
            calls.set(calls.get() + 1);
            Ok(1.0)
        })
        .unwrap_err();
        assert!(matches!(error, ServiceRunError::ResourceLimit(_)));
        assert_eq!(calls.get(), 0);
        limits.max_batch_runs = 1;
        let config = OptimizationRunConfig {
            max_iterations: 10,
            ..Default::default()
        };
        let error = run_optimization_with_evaluator(&config, limits, &NoAbort, |_| {
            calls.set(calls.get() + 1);
            Ok(1.0)
        })
        .unwrap_err();
        assert!(
            matches!(error, ServiceRunError::ResourceLimit(error) if error.resource == rspice_core::ResourceKind::BatchRuns)
        );
        assert_eq!(calls.get(), 1);
        calls.set(0);
        limits.max_result_values = usize::MAX;
        let config = OptimizationRunConfig {
            max_iterations: usize::MAX,
            ..Default::default()
        };
        let error = run_optimization_with_evaluator(&config, limits, &NoAbort, |_| {
            calls.set(calls.get() + 1);
            Ok(1.0)
        })
        .unwrap_err();
        assert!(
            matches!(error, ServiceRunError::Failure(ref message) if message.contains("cannot be represented"))
        );
        assert_eq!(calls.get(), 0);
    }
}
