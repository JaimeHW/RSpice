#[cfg(test)]
mod expression_value_tests;

use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::netlist::{ElementKind, InstanceBodies, SourceSpec, StepCommand, StepTarget};
use crate::netlist::{ModelDef, StepSweep};
use crate::solver::SimulationResult;
use crate::{Netlist, Value};
use std::borrow::Cow;
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum DeviceStepResolution {
    Device(usize),
    Model(usize),
}

/// Explicit resource bound for Cartesian `.STEP` execution planning.
///
/// The planner does not impose a hidden policy limit. Callers choose a finite
/// maximum appropriate to their execution environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepPlanLimits {
    max_runs: usize,
    max_dimensions: usize,
    max_bindings_per_run: usize,
    max_stored_values: usize,
}

impl StepPlanLimits {
    pub const fn new(
        max_runs: usize,
        max_dimensions: usize,
        max_bindings_per_run: usize,
        max_stored_values: usize,
    ) -> Self {
        Self {
            max_runs,
            max_dimensions,
            max_bindings_per_run,
            max_stored_values,
        }
    }

    pub const fn max_runs(self) -> usize {
        self.max_runs
    }

    pub const fn max_dimensions(self) -> usize {
        self.max_dimensions
    }

    pub const fn max_bindings_per_run(self) -> usize {
        self.max_bindings_per_run
    }

    pub const fn max_stored_values(self) -> usize {
        self.max_stored_values
    }

    /// Derive a STEP planning budget from the engine's general resource
    /// policy. This keeps frontends aligned on one authoritative mapping.
    pub const fn from_resource_limits(limits: crate::ResourceLimits) -> Self {
        Self::new(
            limits.max_batch_runs,
            limits.max_netlist_lines,
            limits.max_result_values,
            limits.max_result_values,
        )
    }
}

#[derive(Debug, Clone)]
enum StepPlanDimension {
    Values(Vec<Value>),
    PendingDataRows {
        row_count: usize,
    },
    DataRows {
        params: Vec<String>,
        rows: Vec<Vec<Value>>,
    },
}

impl StepPlanDimension {
    fn len(&self) -> usize {
        match self {
            Self::Values(values) => values.len(),
            Self::PendingDataRows { row_count } => *row_count,
            Self::DataRows { rows, .. } => rows.len(),
        }
    }

    fn binding_at(&self, index: usize) -> StepPlanBindingValue {
        match self {
            Self::Values(values) => StepPlanBindingValue::Scalar(values[index]),
            Self::PendingDataRows { .. } | Self::DataRows { .. } => {
                StepPlanBindingValue::DataRow(index)
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum StepPlanBindingValue {
    Scalar(Value),
    DataRow(usize),
}

/// Checked, lazy Cartesian plan for one or more parsed `.STEP` commands.
///
/// Combinations are decoded by mixed radix instead of being stored. The first
/// command varies fastest, matching Xyce's nested `.STEP` ordering.
#[derive(Debug, Clone)]
pub struct StepPlan<'a> {
    base_netlist: Cow<'a, Netlist>,
    steps: Vec<StepCommand>,
    dimensions: Vec<StepPlanDimension>,
    total_runs: usize,
    bindings_per_run: usize,
    stored_values: usize,
}

impl StepPlan<'_> {
    pub fn steps(&self) -> &[StepCommand] {
        &self.steps
    }

    pub const fn total_runs(&self) -> usize {
        self.total_runs
    }

    pub const fn bindings_per_run(&self) -> usize {
        self.bindings_per_run
    }

    pub const fn stored_values(&self) -> usize {
        self.stored_values
    }

    /// Detach a checked plan from its caller-owned netlist while preserving
    /// the already validated coordinate dimensions. Frontends can move this
    /// plan out of an abort-aware planning worker and materialize one run at a
    /// time instead of retaining every expanded netlist simultaneously.
    pub fn into_owned(self) -> StepPlan<'static> {
        StepPlan {
            base_netlist: Cow::Owned(self.base_netlist.into_owned()),
            steps: self.steps,
            dimensions: self.dimensions,
            total_runs: self.total_runs,
            bindings_per_run: self.bindings_per_run,
            stored_values: self.stored_values,
        }
    }

    pub fn step_values(&self, run_index: usize) -> Option<Vec<Value>> {
        self.bindings_for_run(run_index).map(|bindings| {
            bindings
                .into_iter()
                .map(|binding| match binding {
                    StepPlanBindingValue::Scalar(value) => value,
                    StepPlanBindingValue::DataRow(row_index) => row_index as Value,
                })
                .collect()
        })
    }

    /// Compare the exact zero-based value index this plan selects from every
    /// dimension with the indices a caller selected for the same run.
    ///
    /// This crate-private identity bridge lets the shared deck materializer
    /// prove that its semantic run coordinate and the legacy reparse machinery
    /// selected the same Cartesian member. The coordinate itself is a planning
    /// type that sits above this layer, so the caller passes the per-dimension
    /// indices it read out of one rather than handing the plan a coordinate to
    /// reach into. Unlike `step_values`, DATA row indices never pass through
    /// `f64`. The comparison allocates nothing and observes cancellation per
    /// dimension.
    pub(crate) fn coordinate_indices_match(
        &self,
        run_index: usize,
        value_indices: impl ExactSizeIterator<Item = usize>,
        abort: &dyn AbortSignal,
    ) -> Result<Option<bool>, SimulationError> {
        if run_index >= self.total_runs {
            return Ok(None);
        }
        if value_indices.len() != self.dimensions.len() {
            return Ok(Some(false));
        }

        let mut quotient = run_index;
        for (dimension, value_index) in self.dimensions.iter().zip(value_indices) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let index = quotient % dimension.len();
            quotient /= dimension.len();
            if index != value_index {
                return Ok(Some(false));
            }
        }
        Ok(Some(true))
    }

    fn bindings_for_run(&self, run_index: usize) -> Option<Vec<StepPlanBindingValue>> {
        if run_index >= self.total_runs {
            return None;
        }

        let mut quotient = run_index;
        let mut bindings = Vec::with_capacity(self.dimensions.len());
        for dimension in &self.dimensions {
            let index = quotient % dimension.len();
            quotient /= dimension.len();
            bindings.push(dimension.binding_at(index));
        }
        Some(bindings)
    }
}

/// A netlist materialized for one checked Cartesian `.STEP` combination.
#[derive(Debug, Clone)]
pub struct MaterializedStepRun {
    run_index: usize,
    step_values: Vec<Value>,
    netlist: Netlist,
}

impl MaterializedStepRun {
    pub const fn run_index(&self) -> usize {
        self.run_index
    }

    pub fn step_values(&self) -> &[Value] {
        &self.step_values
    }

    pub fn netlist(&self) -> &Netlist {
        &self.netlist
    }

    pub fn into_parts(self) -> (Vec<Value>, Netlist) {
        (self.step_values, self.netlist)
    }
}

/// The statistical seed of one `.step` run: the deck's seed and the run's
/// index decide it, so every run draws its own sample and replaying a run
/// redraws that same sample. The first run keeps the deck's own stream, so a
/// sweep of one point agrees with the deck run alone.
fn step_run_seed(deck_seed: u64, run_index: usize) -> u64 {
    if run_index == 0 {
        deck_seed
    } else {
        super::monte_carlo_deck_trial_seed(deck_seed, run_index)
    }
}

impl Engine {
    /// The netlist one `.step` run starts from: the deck with `overrides`
    /// applied, its statistical values drawn for this run. Values drawn while
    /// the deck was read come back through a replay; those drawn for elements
    /// follow the stream at the build.
    fn step_run_netlist(
        netlist: &Netlist,
        overrides: &[(String, Value)],
        run_index: usize,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        let seed = step_run_seed(netlist.params.random().seed(), run_index);
        if overrides.is_empty() && (run_index == 0 || netlist.params.parse_statistical_draws() == 0)
        {
            let mut stepped = netlist.clone();
            if run_index != 0 {
                stepped.params.set_random_seed(seed);
            }
            return Ok((stepped, 0));
        }
        Self::replay_parameter_overrides_with_seed(
            netlist,
            overrides,
            super::sensitivity::ReplayCapture::default(),
            Some(seed),
            resource_limits,
            abort,
        )
    }

    fn push_step_result(
        &self,
        results: &mut Vec<(Value, SimulationResult)>,
        retained_values: &mut usize,
        value: Value,
        result: SimulationResult,
    ) -> Result<(), SimulationError> {
        *retained_values = retained_values
            .saturating_add(Self::simulation_result_value_count(&result))
            .saturating_add(1);
        self.ensure_result_values(*retained_values)?;
        results.push((value, result));
        Ok(())
    }

    /// Build a checked Cartesian plan without materializing any run netlists,
    /// with cooperative cancellation.
    pub fn plan_step_commands_with_abort<'a>(
        &self,
        netlist: &'a Netlist,
        steps: &[StepCommand],
        limits: StepPlanLimits,
        abort: &dyn AbortSignal,
    ) -> Result<StepPlan<'a>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        self.ensure_batch_runs(1)?;
        let configured_limits = [
            ("max_runs", limits.max_runs),
            ("max_dimensions", limits.max_dimensions),
            ("max_bindings_per_run", limits.max_bindings_per_run),
            ("max_stored_values", limits.max_stored_values),
        ];
        if let Some((name, _)) = configured_limits.iter().find(|(_, value)| *value == 0) {
            return Err(SimulationError::Circuit(format!(
                ".STEP execution limit {name} must be at least 1; configured limit is 0"
            )));
        }
        if steps.len() > limits.max_dimensions {
            return Err(SimulationError::Circuit(format!(
                ".STEP plan requests {} dimension(s), exceeding configured max_dimensions {}",
                steps.len(),
                limits.max_dimensions
            )));
        }

        let mut dimensions = Vec::new();
        let mut canonical_targets = HashSet::new();
        let mut total_runs = 1usize;
        let mut bindings_per_run = 0usize;
        let mut stored_values = 0usize;
        for (dimension_index, step) in steps.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            let dimension = match &step.sweep {
                StepSweep::Data { table_name } => {
                    let table = Self::validated_data_step_table(netlist, table_name, abort)?;
                    bindings_per_run = checked_step_resource_sum(
                        bindings_per_run,
                        table.params.len(),
                        limits.max_bindings_per_run,
                        "bindings per run",
                    )?;
                    let data_cells = table
                        .rows
                        .len()
                        .checked_mul(table.params.len())
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                ".STEP DATA table '{}' cell count overflows usize",
                                table.name
                            ))
                        })?;
                    stored_values = checked_step_resource_sum(
                        stored_values,
                        data_cells,
                        limits.max_stored_values,
                        "stored values",
                    )?;
                    for param in &table.params {
                        Self::insert_step_target(
                            &mut canonical_targets,
                            Self::resolve_data_step_column(netlist, param)?.0,
                        )?;
                    }
                    StepPlanDimension::PendingDataRows {
                        row_count: table.rows.len(),
                    }
                }
                _ => {
                    let remaining_values = limits.max_stored_values - stored_values;
                    let values = step
                        .sweep
                        .values_bounded_with_abort(remaining_values, abort)
                        .map_err(|error| {
                            error.fold(
                                || SimulationError::Aborted,
                                |requested, limit| SimulationError::Circuit(format!(
                                    ".STEP dimension {} requests {requested} stored value(s), exceeding remaining max_stored_values {limit}",
                                    dimension_index + 1
                                )),
                                || SimulationError::Circuit(format!(
                                    ".STEP dimension {}: {error}",
                                    dimension_index + 1
                                )),
                            )
                        })?;
                    validate_step_values(&values)?;
                    stored_values = checked_step_resource_sum(
                        stored_values,
                        values.len(),
                        limits.max_stored_values,
                        "stored values",
                    )?;
                    let dimension_bindings = if step.target == StepTarget::Temp {
                        3
                    } else {
                        1
                    };
                    bindings_per_run = checked_step_resource_sum(
                        bindings_per_run,
                        dimension_bindings,
                        limits.max_bindings_per_run,
                        "bindings per run",
                    )?;
                    for target in Self::canonical_step_targets(netlist, step)? {
                        Self::insert_step_target(&mut canonical_targets, target)?;
                    }
                    StepPlanDimension::Values(values)
                }
            };
            total_runs = checked_step_cardinality(total_runs, dimension.len(), dimension_index)?;
            self.ensure_batch_runs(total_runs)?;
            if total_runs > limits.max_runs {
                return Err(SimulationError::Circuit(format!(
                    ".STEP Cartesian expansion requests {total_runs} run(s), exceeding configured limit {}",
                    limits.max_runs
                )));
            }
            dimensions.push(dimension);
        }

        // DATA coordinates are copied only after the complete Cartesian count
        // has been checked against overflow and the caller's execution limit.
        for (step, dimension) in steps.iter().zip(dimensions.iter_mut()) {
            if let StepPlanDimension::PendingDataRows { .. } = dimension {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let StepSweep::Data { table_name } = &step.sweep else {
                    return Err(SimulationError::Circuit(
                        "Internal .STEP DATA plan mismatch".to_string(),
                    ));
                };
                let table = netlist
                    .data_tables
                    .iter()
                    .find(|table| table.name.eq_ignore_ascii_case(table_name))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            ".STEP DATA table '{table_name}' disappeared while planning"
                        ))
                    })?;
                let (params, rows) = Self::copy_data_step_coordinates(netlist, table, abort)?;
                *dimension = StepPlanDimension::DataRows { params, rows };
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
            }
        }

        Ok(StepPlan {
            base_netlist: Cow::Borrowed(netlist),
            steps: steps.to_vec(),
            dimensions,
            total_runs,
            bindings_per_run,
            stored_values,
        })
    }

    /// Materialize one indexed member of a checked `.STEP` plan with
    /// cooperative cancellation.
    ///
    /// The plan retains its immutable planning base, so DATA coordinates and
    /// target resolution cannot be applied to a different netlist.
    pub fn materialize_step_run_with_abort(
        &self,
        plan: &StepPlan<'_>,
        run_index: usize,
        abort: &dyn AbortSignal,
    ) -> Result<MaterializedStepRun, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let bindings = plan.bindings_for_run(run_index).ok_or_else(|| {
            SimulationError::Circuit(format!(
                ".STEP run index {run_index} is outside planned cardinality {}",
                plan.total_runs
            ))
        })?;
        let (step_values, netlist) = self.materialize_step_bindings(
            plan.base_netlist.as_ref(),
            &plan.steps,
            &plan.dimensions,
            &bindings,
            run_index,
            abort,
        )?;
        Ok(MaterializedStepRun {
            run_index,
            step_values,
            netlist,
        })
    }

    fn materialize_step_bindings(
        &self,
        base_netlist: &Netlist,
        steps: &[StepCommand],
        dimensions: &[StepPlanDimension],
        bindings: &[StepPlanBindingValue],
        run_index: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, Netlist), SimulationError> {
        if steps.len() != bindings.len() || steps.len() != dimensions.len() {
            return Err(SimulationError::Circuit(
                "Internal .STEP plan dimension mismatch".to_string(),
            ));
        }

        let mut step_values = Vec::with_capacity(bindings.len());
        let mut reparse_overrides = Vec::new();
        let mut temperature = None;
        let mut ast_bindings = Vec::new();
        for ((step, dimension), binding) in
            steps.iter().zip(dimensions).zip(bindings.iter().copied())
        {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            match binding {
                StepPlanBindingValue::DataRow(row_index) => {
                    let StepSweep::Data { .. } = &step.sweep else {
                        return Err(SimulationError::Circuit(
                            "Internal .STEP DATA binding mismatch".to_string(),
                        ));
                    };
                    let StepPlanDimension::DataRows { params, rows } = dimension else {
                        return Err(SimulationError::Circuit(
                            "Internal .STEP DATA coordinate mismatch".to_string(),
                        ));
                    };
                    let row = rows.get(row_index).ok_or_else(|| {
                        SimulationError::Circuit(format!(".STEP DATA plan has no row {row_index}"))
                    })?;
                    reparse_overrides.extend(params.iter().cloned().zip(row.iter().copied()));
                    step_values.push(row_index as Value);
                }
                StepPlanBindingValue::Scalar(value) => {
                    step_values.push(value);
                    match step.target {
                        StepTarget::Param => {
                            reparse_overrides.push((step.name.clone(), value));
                        }
                        StepTarget::Temp => {
                            // The parser derives TEMPER and VT from the run
                            // temperature unless the source declares them.
                            reparse_overrides.push(("TEMP".to_string(), value));
                            temperature = Some(value);
                        }
                        StepTarget::Device | StepTarget::Model => {
                            ast_bindings.push((step, value));
                        }
                    }
                }
            }
        }

        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (mut netlist, _) = Self::step_run_netlist(
            base_netlist,
            &reparse_overrides,
            run_index,
            self.config.resource_limits,
            abort,
        )?;
        if let Some(temp_c) = temperature {
            apply_temperature_scalars(&mut netlist, temp_c);
        }
        for (step, value) in ast_bindings {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            Self::apply_ast_step_value_in_place(&mut netlist, step, value)?;
        }
        Ok((step_values, netlist))
    }

    fn insert_step_target(
        targets: &mut HashSet<String>,
        target: String,
    ) -> Result<(), SimulationError> {
        if !targets.insert(target.clone()) {
            return Err(SimulationError::Circuit(format!(
                "Duplicate .STEP target '{target}' has ambiguous nested-sweep semantics"
            )));
        }
        Ok(())
    }

    fn canonical_step_targets(
        netlist: &Netlist,
        step: &StepCommand,
    ) -> Result<Vec<String>, SimulationError> {
        let name = step.name.to_ascii_uppercase();
        match step.target {
            StepTarget::Param => Ok(vec![format!("PARAM:{name}")]),
            // `TEMPER` and `VT` follow the temperature unless the deck binds
            // them, and are then targets of their own.
            StepTarget::Temp => Ok(["TEMP", "TEMPER", "VT"]
                .into_iter()
                .filter(|name| *name == "TEMP" || netlist.params.is_temperature_default(name))
                .map(|name| format!("PARAM:{name}"))
                .collect()),
            StepTarget::Model => {
                let explicit_param = step.param_name.as_deref().ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        ".STEP MODEL {} requires an explicit parameter name",
                        step.name
                    ))
                })?;
                let model = Self::find_step_model(netlist, &step.name)?;
                Ok(vec![format!(
                    "MODEL:{}:{}",
                    model.name.to_ascii_uppercase(),
                    explicit_param.to_ascii_uppercase()
                )])
            }
            StepTarget::Device if step.name.contains(':') => {
                let element = Self::resolve_hierarchical_step_element(netlist, &step.name)?;
                let param =
                    Self::canonical_device_parameter(&element.kind, step.param_name.as_deref());
                Ok(vec![format!("DEVICE:{name}:{param}")])
            }
            StepTarget::Device => {
                match Self::resolve_device_or_model_step_target(
                    netlist,
                    &step.name,
                    step.param_name.as_deref(),
                )? {
                    DeviceStepResolution::Device(index) => {
                        let element = netlist.elements.get(index).ok_or_else(|| {
                            SimulationError::Circuit(
                                "Internal .STEP device target index error".to_string(),
                            )
                        })?;
                        let param = Self::canonical_device_parameter(
                            &element.kind,
                            step.param_name.as_deref(),
                        );
                        Ok(vec![format!(
                            "DEVICE:{}:{param}",
                            element.name.to_ascii_uppercase()
                        )])
                    }
                    DeviceStepResolution::Model(index) => {
                        let model = netlist.models.get(index).ok_or_else(|| {
                            SimulationError::Circuit(
                                "Internal .STEP model target index error".to_string(),
                            )
                        })?;
                        let param = step
                            .param_name
                            .as_deref()
                            .unwrap_or("VALUE")
                            .to_ascii_uppercase();
                        Ok(vec![format!(
                            "MODEL:{}:{param}",
                            model.name.to_ascii_uppercase()
                        )])
                    }
                }
            }
        }
    }

    /// Resolve one `.STEP DATA` column to its canonical plan target and to the
    /// override key the reparse applies for each row.
    ///
    /// Xyce sets each column by name (N_ANP_SweepParam.C:541, `setParam`) and
    /// resolves that name as `setParameter` does (N_DEV_DeviceMgr.C:6505-6634):
    /// TEMP is an artificial parameter, a global parameter comes next, then the
    /// default parameter of a device of that name, and any other name is an
    /// error ("Unable to find parameter"). A bare `R1` column therefore steps
    /// the resistance of `R1` unless a parameter `R1` is declared.
    fn resolve_data_step_column(
        netlist: &Netlist,
        name: &str,
    ) -> Result<(String, String), SimulationError> {
        let column = name.trim();
        if column.eq_ignore_ascii_case("TEMP") || netlist.params.has_any_parameter_binding(column) {
            let parameter = column.to_ascii_uppercase();
            return Ok((format!("PARAM:{parameter}"), parameter));
        }
        let (device_name, param_name) = match column.split_once(':') {
            Some((device_name, param_name)) => {
                if column.split(':').any(str::is_empty) {
                    return Err(SimulationError::Circuit(format!(
                        ".STEP DATA column '{name}' has an empty device or parameter name"
                    )));
                }
                if let Some((path, param_name)) = column.rsplit_once(':')
                    && path.contains(':')
                {
                    // `x1:mp:l` is the `l` of `mp` inside instance `x1`, the
                    // device a hierarchical `.STEP x1:mp:l` steps.
                    let element = Self::resolve_hierarchical_step_element(netlist, path)?;
                    let param = Self::canonical_device_parameter(&element.kind, Some(param_name));
                    let path = path.to_ascii_uppercase();
                    return Ok((format!("DEVICE:{path}:{param}"), format!("{path}:{param}")));
                }
                (device_name, Some(param_name))
            }
            None => (column, None),
        };
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(device_name))
            .ok_or_else(|| {
                SimulationError::Circuit(if param_name.is_some() {
                    format!(
                        ".STEP DATA column '{name}' references unknown top-level device '{device_name}'"
                    )
                } else {
                    format!(
                        ".STEP DATA column '{name}' names no declared parameter and no top-level device"
                    )
                })
            })?;
        let param = Self::canonical_device_parameter(&element.kind, param_name);
        let device = element.name.to_ascii_uppercase();
        Ok((
            format!("DEVICE:{device}:{param}"),
            format!("{device}:{param}"),
        ))
    }

    pub(in crate::engine) fn canonical_device_parameter(
        kind: &ElementKind,
        param_name: Option<&str>,
    ) -> String {
        let raw = param_name.unwrap_or("VALUE").trim().to_ascii_uppercase();
        macro_rules! alias {
            ($names:expr, $canonical:expr) => {
                $names
                    .iter()
                    .any(|name| raw.eq_ignore_ascii_case(name))
                    .then_some($canonical)
            };
        }
        let canonical = match kind {
            ElementKind::Resistor { .. } => alias!(&["R", "VALUE"], "R")
                .or_else(|| alias!(&["L", "LENGTH"], "L"))
                .or_else(|| alias!(&["W", "WIDTH"], "W"))
                .or_else(|| alias!(&["A", "AREA"], "AREA"))
                .or_else(|| alias!(&["M", "MULT"], "M"))
                .or_else(|| alias!(&["NRS", "NRSQ", "NSQ", "SQUARES"], "NRS"))
                .or_else(|| alias!(&["TC", "TC1"], "TC1"))
                .or_else(|| alias!(&["NOISY", "NOISE"], "NOISY")),
            ElementKind::Capacitor { .. } => alias!(&["C", "CAP", "VALUE", "CAPACITANCE"], "C")
                .or_else(|| alias!(&["L", "LENGTH"], "L"))
                .or_else(|| alias!(&["W", "WIDTH"], "W"))
                .or_else(|| alias!(&["M", "MULT"], "M")),
            ElementKind::Inductor { .. } => alias!(&["L", "IND", "VALUE", "INDUCTANCE"], "L")
                .or_else(|| alias!(&["M", "MULT"], "M")),
            ElementKind::JilesAthertonInductor { .. } => {
                alias!(&["L", "VALUE", "INDUCTANCE"], "L")
            }
            ElementKind::VoltageSource(_) | ElementKind::CurrentSource(_) => {
                alias!(&["DC", "VALUE"], "DC")
                    .or_else(|| alias!(&["V0", "VO", "OFFSET"], "V0"))
                    .or_else(|| alias!(&["VA", "AMPLITUDE"], "VA"))
                    .or_else(|| alias!(&["F", "FREQ", "FREQUENCY"], "FREQ"))
                    .or_else(|| alias!(&["THETA", "DAMPING"], "THETA"))
            }
            ElementKind::Vcvs { .. } | ElementKind::Cccs { .. } => {
                alias!(&["GAIN", "VALUE"], "GAIN")
            }
            ElementKind::Vccs { .. } => alias!(&["GM", "TRANSCONDUCTANCE", "VALUE"], "GM")
                .or_else(|| alias!(&["M", "MULT"], "M")),
            ElementKind::Ccvs { .. } => alias!(&["RM", "TRANSRESISTANCE", "VALUE"], "RM"),
            ElementKind::BehavioralVoltage { .. } | ElementKind::BehavioralCurrent { .. } => {
                alias!(&["M", "MULT"], "M")
                    .or_else(|| alias!(&["TC", "TC1"], "TC1"))
                    .or_else(|| alias!(&["TC2"], "TC2"))
            }
            ElementKind::Coupling { .. } => alias!(&["K", "COUPLING", "VALUE"], "K"),
            ElementKind::Mosfet { .. } => alias!(&["DELVT0"], "DELVTO"),
            ElementKind::TransmissionLine { .. } => {
                alias!(&["Z0", "VALUE"], "Z0").or_else(|| alias!(&["F", "FREQ"], "FREQ"))
            }
            _ => None,
        };
        canonical.unwrap_or(&raw).to_string()
    }

    pub(in crate::engine) fn resolve_hierarchical_step_element<'a>(
        netlist: &'a Netlist,
        target_name: &str,
    ) -> Result<Cow<'a, crate::netlist::Element>, SimulationError> {
        let segments = target_name.split(':').collect::<Vec<_>>();
        if segments.len() < 2 || segments.iter().any(|segment| segment.is_empty()) {
            return Err(SimulationError::Circuit(format!(
                ".STEP hierarchical DEVICE target '{target_name}' is malformed"
            )));
        }
        let root = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(segments[0]))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE root instance '{}' not found in netlist",
                    segments[0]
                ))
            })?;
        let ElementKind::Subcircuit { subckt_name, .. } = &root.kind else {
            return Err(SimulationError::Circuit(format!(
                ".STEP hierarchical DEVICE root '{}' is not a subcircuit instance",
                segments[0]
            )));
        };
        let bodies = InstanceBodies::new(netlist);
        let mut path = root.name.clone();
        let mut subcircuit_name = subckt_name.clone();
        for (index, segment) in segments[1..].iter().enumerate() {
            let definition = netlist
                .subcircuits
                .iter()
                .find(|definition| definition.name.eq_ignore_ascii_case(&subcircuit_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        ".STEP hierarchical DEVICE target '{target_name}' references undefined subcircuit '{subcircuit_name}'"
                    ))
                })?;
            let element = bodies
                .elements(&path, definition)
                .find(|element| element.name.eq_ignore_ascii_case(segment))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        ".STEP hierarchical DEVICE target '{target_name}' cannot find '{segment}' inside subcircuit '{}'",
                        definition.name
                    ))
                })?;
            if index == segments.len() - 2 {
                return Ok(element);
            }
            let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                return Err(SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE path component '{segment}' in '{target_name}' is not a subcircuit instance"
                )));
            };
            subcircuit_name = subckt_name.clone();
            path = format!("{path}.{}", element.name);
        }
        unreachable!("hierarchical target has at least one child segment")
    }

    /// Run .STEP parametric sweep
    ///
    /// Executes multiple simulations with different parameter values.
    /// Returns all results indexed by step values.
    pub fn run_step(
        &self,
        netlist: &Netlist,
        param_name: &str,
        values: &[Value],
    ) -> Result<Vec<(Value, SimulationResult)>, SimulationError> {
        self.run_step_with_abort(netlist, param_name, values, &NoAbort)
    }

    /// Run a parameter sweep with cooperative cancellation.
    pub fn run_step_with_abort(
        &self,
        netlist: &Netlist,
        param_name: &str,
        values: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(Value, SimulationResult)>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        validate_step_values(values)?;
        self.ensure_batch_runs(values.len())?;

        let mut results = Vec::with_capacity(values.len());
        let mut retained_values = 0usize;
        let mut any_binding = false;

        for (run_index, &value) in values.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (modified_netlist, rebuilt) = Self::step_run_netlist(
                netlist,
                &[(param_name.to_ascii_uppercase(), value)],
                run_index,
                self.config.resource_limits,
                abort,
            )?;
            any_binding |= rebuilt > 0;

            match self.run_dc_op_with_abort(&modified_netlist, abort) {
                Ok(result) => {
                    self.push_step_result(&mut results, &mut retained_values, value, result)?
                }
                Err(e) => return Err(step_point_error("PARAM", param_name, value, e)),
            }
        }

        if netlist.source_text.is_some() && !any_binding {
            return Err(SimulationError::Circuit(format!(
                "Parameter '{}' is not bound to any netlist expression",
                param_name
            )));
        }

        Ok(results)
    }

    /// Expand a `.STEP` command into one netlist per sweep run.
    pub fn step_netlists_for_command(
        &self,
        netlist: &Netlist,
        step_cmd: &StepCommand,
        values: &[Value],
    ) -> Result<Vec<(Value, Netlist)>, SimulationError> {
        self.step_netlists_for_command_with_abort(netlist, step_cmd, values, &NoAbort)
    }

    pub fn step_netlists_for_command_with_abort(
        &self,
        netlist: &Netlist,
        step_cmd: &StepCommand,
        values: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(Value, Netlist)>, SimulationError> {
        if let StepSweep::Data { table_name } = &step_cmd.sweep {
            return self.data_step_netlists_for_table(netlist, table_name, abort);
        }

        validate_step_values(values)?;
        self.ensure_batch_runs(values.len())?;

        let mut stepped = Vec::with_capacity(values.len());
        let mut any_binding = false;
        for (run_index, &value) in values.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (netlist, bindings) =
                self.step_netlist_for_command_value(netlist, step_cmd, value, run_index, abort)?;
            any_binding |= bindings > 0;
            stepped.push((value, netlist));
        }

        if step_cmd.target == StepTarget::Param && netlist.source_text.is_some() && !any_binding {
            return Err(SimulationError::Circuit(format!(
                "Parameter '{}' is not bound to any netlist expression",
                step_cmd.name
            )));
        }

        Ok(stepped)
    }

    fn data_step_netlists_for_table(
        &self,
        netlist: &Netlist,
        table_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(Value, Netlist)>, SimulationError> {
        let table = Self::validated_data_step_table(netlist, table_name, abort)?;
        self.ensure_batch_runs(table.rows.len())?;

        let keys = table
            .params
            .iter()
            .map(|param| Self::resolve_data_step_column(netlist, param).map(|(_, key)| key))
            .collect::<Result<Vec<_>, _>>()?;
        let mut stepped = Vec::with_capacity(table.rows.len());
        for (row_index, row) in table.rows.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let overrides = keys
                .iter()
                .cloned()
                .zip(row.iter().copied())
                .collect::<Vec<_>>();
            let (netlist, _) = Self::step_run_netlist(
                netlist,
                &overrides,
                row_index,
                self.config.resource_limits,
                abort,
            )?;
            stepped.push((row_index as Value, netlist));
        }

        Ok(stepped)
    }

    fn validated_data_step_table<'a>(
        netlist: &'a Netlist,
        table_name: &str,
        abort: &dyn AbortSignal,
    ) -> Result<&'a crate::netlist::DataTable, SimulationError> {
        let table = netlist
            .data_tables
            .iter()
            .find(|table| table.name.eq_ignore_ascii_case(table_name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(".STEP DATA table '{table_name}' not found"))
            })?;
        if table.params.is_empty() {
            return Err(SimulationError::Circuit(format!(
                ".STEP DATA table '{}' has no parameter columns",
                table.name
            )));
        }
        if table.rows.is_empty() {
            return Err(SimulationError::Circuit(format!(
                ".STEP DATA table '{}' has no rows",
                table.name
            )));
        }

        for (row_index, row) in table.rows.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if row.len() != table.params.len() {
                return Err(SimulationError::Circuit(format!(
                    ".STEP DATA table '{}' row {} has {} value(s), expected {}",
                    table.name,
                    row_index,
                    row.len(),
                    table.params.len()
                )));
            }
            for (column_index, value) in row.iter().enumerate() {
                if column_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if !value.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        ".STEP DATA table '{}' row {} contains non-finite value {}",
                        table.name, row_index, value
                    )));
                }
            }
        }
        Ok(table)
    }

    /// Copy a DATA table's rows, with each column resolved to the override key
    /// its rows bind (see `resolve_data_step_column`).
    fn copy_data_step_coordinates(
        netlist: &Netlist,
        table: &crate::netlist::DataTable,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<String>, Vec<Vec<Value>>), SimulationError> {
        let mut params = Vec::with_capacity(table.params.len());
        for (index, param) in table.params.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            params.push(Self::resolve_data_step_column(netlist, param)?.1);
        }

        let mut rows = Vec::with_capacity(table.rows.len());
        let mut cell_index = 0usize;
        for row in &table.rows {
            let mut copied_row = Vec::with_capacity(row.len());
            for value in row {
                if cell_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                copied_row.push(*value);
                cell_index += 1;
            }
            rows.push(copied_row);
        }
        Ok((params, rows))
    }

    fn step_netlist_for_command_value(
        &self,
        netlist: &Netlist,
        step_cmd: &StepCommand,
        value: Value,
        run_index: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        match step_cmd.target {
            StepTarget::Param => Self::step_run_netlist(
                netlist,
                &[(step_cmd.name.to_ascii_uppercase(), value)],
                run_index,
                self.config.resource_limits,
                abort,
            ),
            StepTarget::Device | StepTarget::Model => {
                let (mut stepped, _) = Self::step_run_netlist(
                    netlist,
                    &[],
                    run_index,
                    self.config.resource_limits,
                    abort,
                )?;
                Self::apply_ast_step_value_in_place(&mut stepped, step_cmd, value)?;
                Ok((stepped, 1))
            }
            StepTarget::Temp => self.step_temperature_run_netlist(netlist, value, run_index, abort),
        }
    }

    // An inner sweep must be able to replay all the other expressions from
    // the source. Retain the outer assignment in the same overlay as .DC
    // and alter, so it is reapplied after each such replay.
    fn apply_ast_step_value_in_place(
        netlist: &mut Netlist,
        step_cmd: &StepCommand,
        value: Value,
    ) -> Result<(), SimulationError> {
        Self::apply_step_target(
            netlist,
            step_cmd.target,
            &step_cmd.name,
            step_cmd.param_name.as_deref(),
            value,
        )
    }

    pub(super) fn apply_step_target(
        netlist: &mut Netlist,
        target: StepTarget,
        name: &str,
        param_name: Option<&str>,
        value: Value,
    ) -> Result<(), SimulationError> {
        let model = match target {
            StepTarget::Device if name.contains(':') => {
                let element = Self::resolve_hierarchical_step_element(netlist, name)?;
                let parameter = Self::canonical_device_parameter(&element.kind, param_name);
                Self::apply_hierarchical_device_step_value(netlist, name, Some(&parameter), value)?;
                netlist.retain_device_parameter((name.to_ascii_uppercase(), parameter), value);
                return Ok(());
            }
            StepTarget::Device => {
                match Self::resolve_device_or_model_step_target(netlist, name, param_name)? {
                    DeviceStepResolution::Device(device_idx) => {
                        // An electronic load's setpoint is the private source
                        // that carries its value and waveform.
                        let device_idx = match netlist.elements.get(device_idx) {
                            Some(element)
                                if matches!(element.kind, ElementKind::ElectronicLoad { .. })
                                    && param_name.is_none_or(|name| {
                                        name.eq_ignore_ascii_case("DC")
                                            || name.eq_ignore_ascii_case("VALUE")
                                    }) =>
                            {
                                let holder = format!("V{}#WAVE", element.name.to_ascii_uppercase());
                                netlist
                                    .elements
                                    .iter()
                                    .position(|element| element.name.eq_ignore_ascii_case(&holder))
                                    .unwrap_or(device_idx)
                            }
                            _ => device_idx,
                        };
                        let element = netlist.elements.get_mut(device_idx).ok_or_else(|| {
                            SimulationError::Circuit("Internal step device index error".to_string())
                        })?;
                        Self::apply_device_step_value(element, param_name, value)?;
                        let key = (
                            element.name.to_ascii_uppercase(),
                            Self::canonical_device_parameter(&element.kind, param_name),
                        );
                        netlist.retain_device_parameter(key, value);
                        return Ok(());
                    }
                    DeviceStepResolution::Model(index) => &mut netlist.models[index],
                }
            }
            StepTarget::Model => Self::find_step_model_mut(netlist, name)?,
            StepTarget::Param | StepTarget::Temp => {
                return Err(SimulationError::Circuit(
                    "Internal non-AST .STEP binding reached AST materialization".to_string(),
                ));
            }
        };
        let param_name = param_name.ok_or_else(|| {
            SimulationError::Circuit(format!(
                ".STEP MODEL {name} requires an explicit parameter name"
            ))
        })?;
        Self::apply_model_step_value(model, param_name, value);
        let key = (
            model.name.to_ascii_uppercase(),
            param_name.to_ascii_uppercase(),
        );
        netlist.retain_model_parameter(key, value);
        Ok(())
    }

    pub(super) fn step_temperature_netlist(
        &self,
        netlist: &Netlist,
        value: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        self.step_temperature_run_netlist(netlist, value, 0, abort)
    }

    fn step_temperature_run_netlist(
        &self,
        netlist: &Netlist,
        value: Value,
        run_index: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        if !value.is_finite() || value <= -273.15 {
            return Err(SimulationError::Circuit(
                "Run temperature must be finite and above absolute zero".into(),
            ));
        }
        let overrides = [("TEMP".to_string(), value)];
        let (mut stepped, bindings) = Self::step_run_netlist(
            netlist,
            &overrides,
            run_index,
            self.config.resource_limits,
            abort,
        )?;
        apply_temperature_scalars(&mut stepped, value);
        Ok((stepped, bindings.max(1)))
    }

    fn resolve_device_or_model_step_target(
        netlist: &Netlist,
        target_name: &str,
        param_name: Option<&str>,
    ) -> Result<DeviceStepResolution, SimulationError> {
        if let Some(device_idx) = netlist
            .elements
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(target_name))
        {
            return Ok(DeviceStepResolution::Device(device_idx));
        }

        if param_name.is_some()
            && let Some(model_idx) = netlist
                .models
                .iter()
                .position(|m| m.name.eq_ignore_ascii_case(target_name))
        {
            return Ok(DeviceStepResolution::Model(model_idx));
        }

        Err(SimulationError::Circuit(format!(
            ".STEP DEVICE target '{}' not found in netlist",
            target_name
        )))
    }

    pub(in crate::engine) fn apply_hierarchical_device_step_value(
        stepped: &mut Netlist,
        target_name: &str,
        param_name: Option<&str>,
        value: Value,
    ) -> Result<(), SimulationError> {
        let segments = target_name.split(':').collect::<Vec<_>>();
        if segments.len() < 2 || segments.iter().any(|segment| segment.is_empty()) {
            return Err(SimulationError::Circuit(format!(
                ".STEP hierarchical DEVICE target '{target_name}' is malformed"
            )));
        }

        let root_index = stepped
            .elements
            .iter()
            .position(|element| element.name.eq_ignore_ascii_case(segments[0]))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE root instance '{}' not found in netlist",
                    segments[0]
                ))
            })?;
        let root_subcircuit = match &stepped.elements[root_index].kind {
            ElementKind::Subcircuit { subckt_name, .. } => subckt_name.clone(),
            _ => {
                return Err(SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE root '{}' is not a subcircuit instance",
                    segments[0]
                )));
            }
        };

        let (specialized_root, specialized_definitions) = Self::specialize_step_subcircuit(
            &InstanceBodies::new(stepped),
            &stepped.elements[root_index].name,
            &root_subcircuit,
            &segments[1..],
            target_name,
            param_name,
            value,
            0,
        )?;
        if let ElementKind::Subcircuit { subckt_name, .. } = &mut stepped.elements[root_index].kind
        {
            *subckt_name = specialized_root;
        }
        stepped.subcircuits.extend(specialized_definitions);
        Ok(())
    }

    /// A copy of `subcircuit_name` for the instance `instance`, with the
    /// device `path` leads to from there set to `value`.
    #[allow(clippy::too_many_arguments)]
    fn specialize_step_subcircuit(
        bodies: &InstanceBodies<'_>,
        instance: &str,
        subcircuit_name: &str,
        path: &[&str],
        full_target: &str,
        param_name: Option<&str>,
        value: Value,
        depth: usize,
    ) -> Result<(String, Vec<crate::netlist::SubcircuitDef>), SimulationError> {
        let definitions = &bodies.netlist().subcircuits;
        let original = definitions
            .iter()
            .find(|definition| definition.name.eq_ignore_ascii_case(subcircuit_name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE target '{full_target}' references undefined subcircuit '{subcircuit_name}'"
                ))
            })?;
        let target = path.first().copied().ok_or_else(|| {
            SimulationError::Circuit(format!(
                ".STEP hierarchical DEVICE target '{full_target}' has no leaf device"
            ))
        })?;
        let (number, held) = bodies
            .numbered_elements(instance, original)
            .find(|(_, element)| element.name.eq_ignore_ascii_case(target))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP hierarchical DEVICE target '{full_target}' cannot find '{target}' inside subcircuit '{}'",
                    original.name
                ))
            })?;

        let mut specialized = original.clone();
        let element = specialized
            .body
            .elements_mut()
            .nth(number)
            .expect("a copy of a definition has the definition's elements");
        let mut generated_definitions = Vec::new();
        if path.len() == 1 {
            Self::apply_device_step_value(element, param_name, value)?;
        } else {
            let child_subcircuit = match &held.kind {
                ElementKind::Subcircuit { subckt_name, .. } => subckt_name.clone(),
                _ => {
                    return Err(SimulationError::Circuit(format!(
                        ".STEP hierarchical DEVICE path component '{target}' in '{full_target}' is not a subcircuit instance"
                    )));
                }
            };
            let (specialized_child, mut child_definitions) = Self::specialize_step_subcircuit(
                bodies,
                &format!("{instance}.{}", held.name),
                &child_subcircuit,
                &path[1..],
                full_target,
                param_name,
                value,
                depth + 1,
            )?;
            if let ElementKind::Subcircuit { subckt_name, .. } = &mut element.kind {
                *subckt_name = specialized_child;
            }
            generated_definitions.append(&mut child_definitions);
        }

        let sanitized_target = full_target
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>();
        let specialized_name =
            format!("__RSPICE_STEP_{sanitized_target}_{depth}_{}", original.name);
        if definitions
            .iter()
            .chain(generated_definitions.iter())
            .any(|definition| definition.name.eq_ignore_ascii_case(&specialized_name))
        {
            return Err(SimulationError::Circuit(format!(
                ".STEP hierarchical DEVICE specialization name '{specialized_name}' collides with an existing subcircuit"
            )));
        }
        specialized.name = specialized_name.clone();
        generated_definitions.push(specialized);
        Ok((specialized_name, generated_definitions))
    }

    fn find_step_model_mut<'a>(
        netlist: &'a mut Netlist,
        model_name: &str,
    ) -> Result<&'a mut ModelDef, SimulationError> {
        netlist
            .models
            .iter_mut()
            .find(|model| model.name.eq_ignore_ascii_case(model_name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP MODEL target '{}' not found in netlist",
                    model_name
                ))
            })
    }

    fn find_step_model<'a>(
        netlist: &'a Netlist,
        model_name: &str,
    ) -> Result<&'a ModelDef, SimulationError> {
        netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(model_name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".STEP MODEL target '{}' not found in netlist",
                    model_name
                ))
            })
    }

    /// A swept model parameter sets the model card's parameter.
    ///
    /// A card that spelled the parameter as an expression keeps that spelling
    /// in `expr_params`, and subcircuit model scoping resolves those
    /// expressions *over* `params` (`netlist::flattener`, the
    /// `scoped_model.params.push` arm of its scoped-model resolution), so the
    /// authored spelling has to go with the number or the sweep is undone the
    /// moment the design elaborates.
    pub(super) fn apply_model_step_value(model: &mut ModelDef, param_name: &str, value: Value) {
        let param_upper = param_name.to_ascii_uppercase();
        model
            .expr_params
            .retain(|(name, _)| !name.eq_ignore_ascii_case(&param_upper));
        if let Some((_, existing)) = model
            .params
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&param_upper))
        {
            *existing = value;
        } else {
            model.params.push((param_upper, value));
        }
    }

    /// A sweep that names a device value SETS THE DEVICE'S VALUE.
    ///
    /// Whatever the deck spelled that field with — a literal, a parameter
    /// expression, or an expression that reads circuit state — the sweep
    /// replaces it for this point: the authored expression for the named field
    /// is dropped, so the builder reads the number the sweep chose and a
    /// state-reading resistor becomes the linear resistor of that value. Both
    /// references agree: ngspice's `alter` writes the device's value after
    /// expression evaluation, and Xyce's `.STEP R1:R` replaces the device
    /// parameter's own expression dependency with the stepped value.
    ///
    /// The override is confined to this point and this field. Every applier
    /// works on a per-point clone of the authored netlist
    /// (`materialize_step_bindings`,
    /// `Engine::replay_parameter_overrides`), so the next point starts again
    /// from the deck, and every field this call does not name keeps its
    /// authored spelling.
    pub(in crate::engine) fn apply_device_step_value(
        element: &mut crate::netlist::Element,
        param_name: Option<&str>,
        value: Value,
    ) -> Result<(), SimulationError> {
        let multiplier = element.current_source_multiplier();
        let kind = &mut element.kind;
        let param_upper = param_name.map(|p| Self::canonical_device_parameter(kind, Some(p)));
        let matches_param = |aliases: &[&str]| -> bool {
            match &param_upper {
                None => true,
                Some(name) => aliases.iter().any(|alias| name.eq_ignore_ascii_case(alias)),
            }
        };
        let set_instance_param = |instance_params: &mut Vec<(String, Value)>,
                                  deferred_params: &mut Vec<(String, String)>,
                                  name: &str,
                                  value: Value| {
            forget_deferred_params(deferred_params, &[name]);
            if let Some((_, existing)) = instance_params
                .iter_mut()
                .find(|(param, _)| param.eq_ignore_ascii_case(name))
            {
                *existing = value;
            } else {
                instance_params.push((name.to_ascii_uppercase(), value));
            }
        };
        let set_instance_param_alias = |instance_params: &mut Vec<(String, Value)>,
                                        deferred_params: &mut Vec<(String, String)>,
                                        aliases: &[&str],
                                        canonical_name: &str,
                                        value: Value| {
            forget_deferred_params(deferred_params, aliases);
            if let Some((name, existing)) = instance_params.iter_mut().find(|(param, _)| {
                aliases
                    .iter()
                    .any(|alias| param.eq_ignore_ascii_case(alias))
            }) {
                *name = canonical_name.to_ascii_uppercase();
                *existing = value;
            } else {
                instance_params.push((canonical_name.to_ascii_uppercase(), value));
            }
        };

        match kind {
            ElementKind::Resistor {
                value: r,
                value_expr,
                model,
                instance_params,
                deferred_params,
            } => {
                match param_upper.as_deref() {
                    None | Some("R") | Some("VALUE") => {
                        *r = value;
                        *value_expr = None;
                        forget_deferred_params(deferred_params, &["R", "VALUE"]);
                        if model.is_some() {
                            set_instance_param(instance_params, deferred_params, "R", value);
                        }
                    }
                    Some(param_name) => {
                        let aliases: &[&str] = match param_name {
                            "L" => &["L", "LENGTH"],
                            "W" => &["W", "WIDTH"],
                            "AREA" => &["A", "AREA"],
                            "M" => &["M", "MULT"],
                            "NRS" => &["NRS", "NRSQ", "NSQ", "SQUARES"],
                            "TC1" => &["TC", "TC1"],
                            "NOISY" => &["NOISY", "NOISE"],
                            "AC"
                            | "SCALE"
                            | "TEMP"
                            | "DTEMP"
                            | "TC2"
                            | "TCE"
                            | "RESISTIVITY"
                            | "HEATCAPACITY"
                            | "THERMAL_L"
                            | "THERMAL_A"
                            | "THERMAL_HEATCAPACITY" => &[param_name],
                            _ => {
                                return Err(SimulationError::Circuit(format!(
                                    "Unsupported resistor step parameter '{param_name}'"
                                )));
                            }
                        };
                        set_instance_param_alias(
                            instance_params,
                            deferred_params,
                            aliases,
                            param_name,
                            value,
                        );
                    }
                }
                Ok(())
            }
            ElementKind::Capacitor {
                value: c,
                value_expr,
                initial_voltage,
                instance_params,
                deferred_params,
                ..
            } => {
                match param_upper.as_deref() {
                    None | Some("C") | Some("CAP") | Some("VALUE") | Some("CAPACITANCE") => {
                        *c = value;
                        *value_expr = None;
                        set_instance_param_alias(
                            instance_params,
                            deferred_params,
                            &["C", "CAP", "VALUE", "CAPACITANCE"],
                            "C",
                            value,
                        );
                    }
                    Some("IC") => {
                        *initial_voltage = Some(value);
                        set_instance_param(instance_params, deferred_params, "IC", value);
                    }
                    Some("L") | Some("LENGTH") => {
                        set_instance_param_alias(
                            instance_params,
                            deferred_params,
                            &["L", "LENGTH"],
                            "L",
                            value,
                        );
                    }
                    Some("W") | Some("WIDTH") => {
                        set_instance_param_alias(
                            instance_params,
                            deferred_params,
                            &["W", "WIDTH"],
                            "W",
                            value,
                        );
                    }
                    Some("M") | Some("MULT") => {
                        set_instance_param_alias(
                            instance_params,
                            deferred_params,
                            &["M", "MULT"],
                            "M",
                            value,
                        );
                    }
                    Some("SCALE") | Some("TEMP") | Some("DTEMP") | Some("TC1") | Some("TC2") => {
                        set_instance_param(
                            instance_params,
                            deferred_params,
                            param_upper.as_deref().expect("param is present"),
                            value,
                        );
                    }
                    Some(_) => {
                        return Err(SimulationError::Circuit(
                            "Unsupported capacitor step parameter; use C, VALUE, CAP, CAPACITANCE, M, MULT, SCALE, L, W, TEMP, DTEMP, TC1, TC2, or IC"
                                .to_string(),
                        ));
                    }
                }
                Ok(())
            }
            ElementKind::Inductor {
                value: l,
                value_expr,
                model,
                instance_params,
                deferred_params,
                ..
            } => {
                match param_upper.as_deref() {
                    None | Some("L") | Some("IND") | Some("VALUE") | Some("INDUCTANCE") => {
                        *l = value;
                        *value_expr = None;
                        forget_deferred_params(
                            deferred_params,
                            &["L", "IND", "VALUE", "INDUCTANCE"],
                        );
                        if model.is_some() {
                            set_instance_param(instance_params, deferred_params, "L", value);
                        }
                    }
                    Some("M") | Some("MULT") | Some("SCALE") | Some("TEMP") | Some("DTEMP")
                    | Some("TC1") | Some("TC2") => {
                        set_instance_param(
                            instance_params,
                            deferred_params,
                            param_upper.as_deref().expect("param is present"),
                            value,
                        );
                    }
                    Some(_) => {
                        return Err(SimulationError::Circuit(
                            "Unsupported inductor step parameter; use L, VALUE, M, MULT, SCALE, TEMP, DTEMP, TC1, or TC2"
                                .to_string(),
                        ));
                    }
                }
                Ok(())
            }
            ElementKind::Mosfet {
                instance_params,
                deferred_params,
                ..
            } => {
                // The instance's geometry and offsets. Each analysis builds
                // the circuit again, which selects the model bin for the new
                // geometry and redoes the instance's setup and temperature
                // update, as ngspice does after `alter @m1[w]`.
                const PARAMETERS: &[&str] = &[
                    "W", "L", "M", "NF", "AD", "AS", "PD", "PS", "NRD", "NRS", "SA", "SB", "SD",
                    "DTEMP", "DELVTO",
                ];
                match param_upper.as_deref() {
                    Some(name) if PARAMETERS.contains(&name) => {
                        set_instance_param(instance_params, deferred_params, name, value);
                    }
                    _ => {
                        return Err(SimulationError::Circuit(
                            "Unsupported MOSFET step parameter; use W, L, M, NF, AD, AS, PD, PS, NRD, NRS, SA, SB, SD, DTEMP, or DELVTO"
                                .to_string(),
                        ));
                    }
                }
                Ok(())
            }
            ElementKind::JilesAthertonInductor { value: l, .. } => {
                if !matches_param(&["L", "VALUE", "INDUCTANCE"]) {
                    return Err(SimulationError::Circuit(
                        "Unsupported Jiles-Atherton inductor step parameter; use L or VALUE"
                            .to_string(),
                    ));
                }
                *l = value;
                Ok(())
            }
            ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
                // SourceSpec holds effective levels. Overrides (and the replay
                // overlay) carry the authored value, just like a .DC sweep.
                let value = match param_upper.as_deref() {
                    None | Some("DC" | "AC" | "ACMAG" | "V0" | "VA" | "VHI" | "VLO") => {
                        let effective = value * multiplier;
                        if !effective.is_finite() {
                            return Err(SimulationError::Circuit(format!(
                                "Source '{}' has a non-finite effective level after scaling {value:e} by {multiplier:e}",
                                element.name
                            )));
                        }
                        effective
                    }
                    _ => value,
                };
                Self::set_source_step_value(spec, param_upper.as_deref(), value)
            }
            ElementKind::Vcvs {
                gain, gain_expr, ..
            }
            | ElementKind::Cccs {
                gain, gain_expr, ..
            } => {
                if !matches_param(&["GAIN", "VALUE"]) {
                    return Err(SimulationError::Circuit(
                        "Unsupported controlled-source step parameter; use GAIN".to_string(),
                    ));
                }
                *gain = value;
                *gain_expr = None;
                Ok(())
            }
            ElementKind::Vccs {
                transconductance,
                transconductance_expr,
                multiplicity,
                ..
            } => {
                // An unnamed target names the device's value, which for a VCCS
                // is GM -- the same reading `canonical_device_parameter` gives
                // the `.DC` and `alter` routes. `M` remains reachable by name.
                match param_upper.as_deref() {
                    None | Some("GM") | Some("TRANSCONDUCTANCE") | Some("VALUE") => {
                        *transconductance = value;
                        *transconductance_expr = None;
                    }
                    Some("M") | Some("MULT") => {
                        multiplicity.value = value;
                        multiplicity.value_expr = None;
                        multiplicity.given = true;
                    }
                    Some(_) => {
                        return Err(SimulationError::Circuit(
                            "Unsupported VCCS step parameter; use GM or M".to_string(),
                        ));
                    }
                }
                Ok(())
            }
            ElementKind::Ccvs {
                transresistance,
                transresistance_expr,
                ..
            } => {
                if !matches_param(&["RM", "TRANSRESISTANCE", "VALUE"]) {
                    return Err(SimulationError::Circuit(
                        "Unsupported CCVS step parameter; use RM".to_string(),
                    ));
                }
                *transresistance = value;
                *transresistance_expr = None;
                Ok(())
            }
            ElementKind::BehavioralVoltage {
                tc1,
                tc2,
                multiplicity,
                ..
            }
            | ElementKind::BehavioralCurrent {
                tc1,
                tc2,
                multiplicity,
                ..
            } => {
                // A behavioral source's value is the expression itself: the
                // element stores no number for this field
                // (`ElementKind::BehavioralVoltage { expression: String, .. }`
                // in `netlist::ast`), so overriding it would mean re-spelling
                // the swept number as deck text and parsing it back. That
                // round trip belongs to no sweep, so the target is refused by
                // name rather than silently landing on a neighbouring field.
                match param_upper.as_deref() {
                    Some("M") | Some("MULT") => {
                        multiplicity.value = value;
                        multiplicity.value_expr = None;
                        multiplicity.given = true;
                    }
                    Some("TC") | Some("TC1") => *tc1 = value,
                    Some("TC2") => *tc2 = value,
                    None | Some("VALUE") => {
                        return Err(SimulationError::Circuit(
                            "A behavioral source's value is an expression, not a number this element stores; sweep M, TC1 or TC2, or sweep a parameter the expression reads"
                                .to_string(),
                        ));
                    }
                    Some(_) => {
                        return Err(SimulationError::Circuit(
                            "Unsupported behavioral-source step parameter; use M, TC1, or TC2"
                                .to_string(),
                        ));
                    }
                }
                Ok(())
            }
            ElementKind::Coupling { coefficient, .. } => {
                if !matches_param(&["K", "COUPLING", "VALUE"]) {
                    return Err(SimulationError::Circuit(
                        "Unsupported coupling step parameter; use K".to_string(),
                    ));
                }
                *coefficient = value;
                Ok(())
            }
            ElementKind::TransmissionLine {
                z0, td, freq, nl, ..
            } => {
                match param_upper.as_deref() {
                    None => *z0 = Some(value),
                    Some("Z0") | Some("VALUE") => *z0 = Some(value),
                    Some("TD") => *td = Some(value),
                    Some("F") | Some("FREQ") => *freq = Some(value),
                    Some("NL") => *nl = Some(value),
                    Some(other) => {
                        return Err(SimulationError::Circuit(format!(
                            "Unsupported transmission-line step parameter '{}' (use Z0, TD, FREQ, NL)",
                            other
                        )));
                    }
                }
                Ok(())
            }
            ElementKind::ElectronicLoad {
                instance_params,
                deferred_params,
                ..
            } => match param_upper.as_deref() {
                Some(name @ ("VKNEE" | "VON" | "LATCH" | "ILIMIT" | "RSLOPE")) => {
                    set_instance_param(instance_params, deferred_params, name, value);
                    Ok(())
                }
                _ => Err(SimulationError::Circuit(
                    "Unsupported electronic load step parameter; step its setpoint (DC) or use \
                     VKNEE, VON, LATCH, ILIMIT or RSLOPE"
                        .to_string(),
                )),
            },
            _ => Err(SimulationError::Circuit(
                "Unsupported .STEP DEVICE target for this element type".to_string(),
            )),
        }
    }

    /// Give an independent source `waveform` as its transient function, in
    /// place of the one it has, keeping its DC and AC values.
    pub(in crate::engine) fn set_source_waveform(
        element: &mut crate::netlist::Element,
        mut waveform: SourceSpec,
    ) -> Result<(), SimulationError> {
        fn replaced(spec: SourceSpec, waveform: SourceSpec) -> SourceSpec {
            match spec {
                SourceSpec::Distortion { inner, f1, f2 } => SourceSpec::Distortion {
                    inner: Box::new(replaced(*inner, waveform)),
                    f1,
                    f2,
                },
                SourceSpec::RfPort { inner, port } => SourceSpec::RfPort {
                    inner: Box::new(replaced(*inner, waveform)),
                    port,
                },
                SourceSpec::Dc(dc_value) | SourceSpec::DcTransient { dc_value, .. } => {
                    SourceSpec::DcTransient {
                        dc_value,
                        transient: Box::new(waveform),
                    }
                }
                SourceSpec::Ac { magnitude, phase } => SourceSpec::AcTransient {
                    ac_magnitude: magnitude,
                    ac_phase: phase,
                    transient: Box::new(waveform),
                },
                SourceSpec::AcTransient {
                    ac_magnitude,
                    ac_phase,
                    ..
                } => SourceSpec::AcTransient {
                    ac_magnitude,
                    ac_phase,
                    transient: Box::new(waveform),
                },
                SourceSpec::DcAc {
                    dc_value,
                    ac_magnitude,
                    ac_phase,
                }
                | SourceSpec::DcAcTransient {
                    dc_value,
                    ac_magnitude,
                    ac_phase,
                    ..
                } => SourceSpec::DcAcTransient {
                    dc_value,
                    ac_magnitude,
                    ac_phase,
                    transient: Box::new(waveform),
                },
                // A bare waveform: its first value is the source's DC value,
                // and the new waveform's is too.
                _ => waveform,
            }
        }
        let multiplier = element.current_source_multiplier();
        if multiplier != 1.0 {
            waveform.scale_amplitudes(multiplier);
        }
        match &mut element.kind {
            ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
                *spec = replaced(std::mem::replace(spec, SourceSpec::Dc(0.0)), waveform);
                Ok(())
            }
            _ => Err(SimulationError::Circuit(
                "a waveform belongs to an independent voltage or current source".to_string(),
            )),
        }
    }

    fn set_source_step_value(
        spec: &mut SourceSpec,
        param_name: Option<&str>,
        value: Value,
    ) -> Result<(), SimulationError> {
        match param_name {
            None | Some("DC") | Some("VALUE") => Self::set_source_dc_value(spec, value),
            Some(
                "V0" | "VO" | "OFFSET" | "VA" | "AMPLITUDE" | "F" | "FREQ" | "FREQUENCY" | "THETA"
                | "DAMPING" | "PHASE",
            ) => Self::set_sin_source_parameter(spec, param_name.unwrap(), value),
            Some("TD") => Self::set_transient_delay_source_parameter(spec, value),
            Some("VHI" | "VLO" | "TR" | "TF" | "TSAMPLE") => {
                Self::set_pat_source_parameter(spec, param_name.unwrap(), value)
            }
            // ngspice's `ac` and `acmag` set the AC magnitude and `acphase`
            // its phase in degrees (spicelib/devices/vsrc/vsrcpar.c:59
            // VSRC_AC), the other one kept; the phase is held in radians.
            Some("AC" | "ACMAG" | "ACPHASE") => {
                let (magnitude, phase) = Self::source_ac(spec).unwrap_or((0.0, 0.0));
                let (magnitude, phase) = if param_name == Some("ACPHASE") {
                    (magnitude, value.to_radians())
                } else {
                    (value, phase)
                };
                *spec = std::mem::replace(spec, SourceSpec::Dc(0.0)).with_ac(magnitude, phase);
                Ok(())
            }
            Some(other) => Err(SimulationError::Circuit(format!(
                "Unsupported source step parameter '{other}'; use DC, VALUE, AC, ACMAG, ACPHASE, SIN parameters V0, VO, VA, FREQ, TD, THETA, PHASE, or PAT parameters VHI, VLO, TD, TR, TF, TSAMPLE"
            ))),
        }
    }

    /// The AC magnitude and phase a source specification carries.
    fn source_ac(spec: &SourceSpec) -> Option<(Value, Value)> {
        match spec {
            SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
                Self::source_ac(inner)
            }
            SourceSpec::Ac { magnitude, phase } => Some((*magnitude, *phase)),
            SourceSpec::DcAc {
                ac_magnitude,
                ac_phase,
                ..
            }
            | SourceSpec::AcTransient {
                ac_magnitude,
                ac_phase,
                ..
            }
            | SourceSpec::DcAcTransient {
                ac_magnitude,
                ac_phase,
                ..
            } => Some((*ac_magnitude, *ac_phase)),
            _ => None,
        }
    }

    fn set_transient_delay_source_parameter(
        spec: &mut SourceSpec,
        value: Value,
    ) -> Result<(), SimulationError> {
        match Self::set_sin_source_parameter(spec, "TD", value) {
            Ok(()) => Ok(()),
            Err(sin_error) => match Self::set_pat_source_parameter(spec, "TD", value) {
                Ok(()) => Ok(()),
                Err(_) => Err(sin_error),
            },
        }
    }

    fn set_sin_source_parameter(
        spec: &mut SourceSpec,
        param_name: &str,
        value: Value,
    ) -> Result<(), SimulationError> {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "SIN source step parameter '{param_name}' must be finite, got {value}"
            )));
        }
        match spec {
            SourceSpec::RfPort { inner, .. } => {
                Self::set_sin_source_parameter(inner, param_name, value)
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::set_sin_source_parameter(transient, param_name, value)
            }
            SourceSpec::Sin {
                offset,
                amplitude,
                frequency,
                delay,
                damping,
                phase,
                ..
            } => {
                match param_name {
                    "V0" | "VO" | "OFFSET" => *offset = value,
                    "VA" | "AMPLITUDE" => *amplitude = value,
                    "F" | "FREQ" | "FREQUENCY" => *frequency = value,
                    "TD" => *delay = value,
                    "THETA" | "DAMPING" => *damping = value,
                    "PHASE" => *phase = value.to_radians(),
                    _ => unreachable!("validated SIN parameter"),
                }
                Ok(())
            }
            // The shared fields belong to the whole source; the amplitude,
            // frequency and phase are the SIN's own, its first tone's.
            SourceSpec::MultiTone(source) => {
                match param_name {
                    "V0" | "VO" | "OFFSET" => source.offset = value,
                    "TD" => source.delay = value,
                    "THETA" | "DAMPING" => source.damping = value,
                    "VA" | "AMPLITUDE" => source.tones_mut()[0].amplitude = value,
                    "F" | "FREQ" | "FREQUENCY" if value > 0.0 => {
                        source.tones_mut()[0].frequency = value
                    }
                    "F" | "FREQ" | "FREQUENCY" => {
                        return Err(SimulationError::Circuit(format!(
                            "a stepped tone frequency must be positive, got {value}"
                        )));
                    }
                    "PHASE" => source.tones_mut()[0].phase = value.to_radians(),
                    _ => unreachable!("validated SIN parameter"),
                }
                Ok(())
            }
            _ => Err(SimulationError::Circuit(format!(
                "Source step parameter '{param_name}' requires a SIN source"
            ))),
        }
    }

    fn set_pat_source_parameter(
        spec: &mut SourceSpec,
        param_name: &str,
        value: Value,
    ) -> Result<(), SimulationError> {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "PAT source step parameter '{param_name}' must be finite, got {value}"
            )));
        }
        match spec {
            SourceSpec::RfPort { inner, .. } => {
                Self::set_pat_source_parameter(inner, param_name, value)
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => {
                Self::set_pat_source_parameter(transient, param_name, value)
            }
            SourceSpec::Pat {
                vhi,
                vlo,
                delay,
                rise,
                fall,
                sample,
                ..
            } => {
                match param_name {
                    "VHI" => *vhi = value,
                    "VLO" => *vlo = value,
                    "TD" => *delay = value,
                    "TR" => {
                        if value <= 0.0 {
                            return Err(SimulationError::Circuit(
                                "PAT TR must be positive".to_string(),
                            ));
                        }
                        *rise = value;
                    }
                    "TF" => {
                        if value <= 0.0 {
                            return Err(SimulationError::Circuit(
                                "PAT TF must be positive".to_string(),
                            ));
                        }
                        *fall = value;
                    }
                    "TSAMPLE" => {
                        if value <= 0.0 {
                            return Err(SimulationError::Circuit(
                                "PAT TSAMPLE must be positive".to_string(),
                            ));
                        }
                        *sample = value;
                    }
                    _ => unreachable!("validated PAT parameter"),
                }
                Ok(())
            }
            _ => Err(SimulationError::Circuit(format!(
                "Source step parameter '{param_name}' requires a PAT source"
            ))),
        }
    }

    pub(in crate::engine) fn set_source_dc_value(
        spec: &mut SourceSpec,
        value: Value,
    ) -> Result<(), SimulationError> {
        match spec {
            SourceSpec::Distortion { inner, .. }
            | SourceSpec::RfPort { inner, .. } => Self::set_source_dc_value(inner, value),
            SourceSpec::AcTransient { .. } => {
                *spec = std::mem::replace(spec, SourceSpec::Dc(0.0)).with_dc_value(value);
                Ok(())
            }
            SourceSpec::Dc(v) => {
                *v = value;
                Ok(())
            }
            SourceSpec::DcAc { dc_value, .. } => {
                *dc_value = value;
                Ok(())
            }
            SourceSpec::DcTransient { dc_value, .. } => {
                *dc_value = value;
                Ok(())
            }
            SourceSpec::DcAcTransient { dc_value, .. } => {
                *dc_value = value;
                Ok(())
            }
            _ => Err(SimulationError::Circuit(
                "Stepping source VALUE/DC is supported for DC, DC+AC, DC+transient, and DC+AC+transient source definitions only"
                    .to_string(),
            )),
        }
    }
}

/// Forget the authored expression for an instance parameter a sweep has set.
///
/// An instance parameter captured inside a subcircuit body is resolved during
/// flattening and merged *over* the already-resolved set
/// (`netlist::flattener::merge_deferred_params`: "a deferred entry overrides a
/// same-named resolved one"), so a sweep that writes only the resolved
/// parameter is undone the moment the design elaborates.
fn forget_deferred_params(deferred_params: &mut Vec<(String, String)>, aliases: &[&str]) {
    deferred_params
        .retain(|(name, _)| !aliases.iter().any(|alias| name.eq_ignore_ascii_case(alias)));
}

pub(super) fn apply_temperature_scalars(netlist: &mut Netlist, temp_c: Value) {
    netlist.options.temp = Some(temp_c);
    netlist.params.set_circuit_temperature(temp_c);
    if let Some(coordinate) = &mut netlist.spectre_statistical_coordinate {
        coordinate.temperature_celsius = temp_c;
    }
}

fn step_point_error(
    target_kind: &str,
    target_name: &str,
    value: Value,
    error: SimulationError,
) -> SimulationError {
    match error {
        error @ SimulationError::Aborted
        | error @ SimulationError::ResourceLimit(_)
        | error @ SimulationError::Configuration(_) => error,
        error => SimulationError::Circuit(format!(
            ".STEP {target_kind} {target_name} = {value} failed: {error}"
        )),
    }
}

fn validate_step_values(values: &[Value]) -> Result<(), SimulationError> {
    if values.is_empty() {
        return Err(SimulationError::Circuit(
            ".STEP produced no sweep values".to_string(),
        ));
    }

    if let Some((index, value)) = values
        .iter()
        .enumerate()
        .find(|(_, value)| !value.is_finite())
    {
        return Err(SimulationError::Circuit(format!(
            ".STEP value at index {index} must be finite, got {value}"
        )));
    }

    Ok(())
}

fn checked_step_cardinality(
    current: usize,
    dimension_len: usize,
    dimension_index: usize,
) -> Result<usize, SimulationError> {
    if dimension_len == 0 {
        return Err(SimulationError::Circuit(format!(
            ".STEP dimension {} produced no sweep values",
            dimension_index + 1
        )));
    }
    let requested = current.checked_mul(dimension_len).ok_or_else(|| {
        SimulationError::Circuit(format!(
            ".STEP Cartesian run count overflows usize at dimension {}",
            dimension_index + 1
        ))
    })?;
    Ok(requested)
}

fn checked_step_resource_sum(
    current: usize,
    additional: usize,
    limit: usize,
    resource: &str,
) -> Result<usize, SimulationError> {
    let requested = current.checked_add(additional).ok_or_else(|| {
        SimulationError::Circuit(format!(".STEP {resource} count overflows usize"))
    })?;
    if requested > limit {
        return Err(SimulationError::Circuit(format!(
            ".STEP plan requests {requested} {resource}, exceeding configured limit {limit}"
        )));
    }
    Ok(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_point_error_preserves_typed_control_plane_errors() {
        assert!(matches!(
            step_point_error("PARAM", "RLOAD", 1_000.0, SimulationError::Aborted),
            SimulationError::Aborted
        ));
        let resource = crate::resource::ResourceLimitError {
            resource: crate::resource::ResourceKind::ResultValues,
            requested: 2,
            limit: 1,
        };
        assert!(matches!(
            step_point_error(
                "PARAM",
                "RLOAD",
                1_000.0,
                SimulationError::ResourceLimit(resource),
            ),
            SimulationError::ResourceLimit(error) if error == resource
        ));

        let adversarial = step_point_error(
            "PARAM",
            "RLOAD",
            1_000.0,
            SimulationError::Circuit("Simulation aborted".to_string()),
        );
        match adversarial {
            SimulationError::Circuit(message) => {
                assert!(message.contains(".STEP PARAM RLOAD = 1000"));
                assert!(message.contains("Simulation aborted"));
            }
            other => panic!("string-like cancellation must remain a circuit error: {other:?}"),
        }
    }
    use crate::engine::{SimulationConfig, SpiceDialect};
    use crate::netlist::{AnalysisCommand, ElementKind, Netlist, SourceSpec};

    fn step_commands(netlist: &Netlist) -> Vec<StepCommand> {
        netlist
            .analyses
            .iter()
            .filter_map(|analysis| match analysis {
                AnalysisCommand::Step(step) => Some(step.clone()),
                _ => None,
            })
            .collect()
    }

    fn plan_limits(max_runs: usize) -> StepPlanLimits {
        StepPlanLimits::new(max_runs, 64, 256, 4096)
    }

    /// A `.STEP DATA=` card over `table`. A parsed deck keeps no other `.STEP`
    /// card beside one, so a test that composes DATA with other dimensions
    /// hands the planner this card itself.
    fn data_step(table: &str) -> StepCommand {
        StepCommand {
            target: StepTarget::Param,
            name: table.to_ascii_uppercase(),
            param_name: None,
            sweep: StepSweep::Data {
                table_name: table.to_ascii_uppercase(),
            },
        }
    }

    #[test]
    fn owned_step_plan_materializes_after_the_source_netlist_is_dropped() {
        let engine = Engine::default();
        let plan = {
            let netlist =
                Netlist::parse("owned plan\n.param rval=1k\nV1 in 0 1\nR1 in 0 {rval}\n.end\n")
                    .expect("fixture parses");
            let steps = [StepCommand {
                target: StepTarget::Param,
                name: "rval".to_string(),
                param_name: None,
                sweep: StepSweep::List(vec![1.0e3, 2.0e3]),
            }];
            engine
                .plan_step_commands_with_abort(&netlist, &steps, plan_limits(2), &NoAbort)
                .expect("step plan is valid")
                .into_owned()
        };

        let materialized = engine
            .materialize_step_run_with_abort(&plan, 1, &NoAbort)
            .expect("owned plan remains materializable");

        assert_eq!(materialized.step_values(), [2.0e3]);
        assert_eq!(materialized.run_index(), 1);
    }

    fn first_step_command(netlist: &Netlist) -> &StepCommand {
        netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                AnalysisCommand::Step(step) => Some(step),
                _ => None,
            })
            .expect("step command parsed")
    }

    #[test]
    fn general_resource_policy_maps_to_step_planning_limits() {
        let resources = crate::ResourceLimits::default().with(|limits| {
            limits.max_batch_runs = 17;
            limits.max_netlist_lines = 23;
            limits.max_result_values = 101;
        });
        let limits = StepPlanLimits::from_resource_limits(resources);
        assert_eq!(limits.max_runs(), 17);
        assert_eq!(limits.max_dimensions(), 23);
        assert_eq!(limits.max_bindings_per_run(), 101);
        assert_eq!(limits.max_stored_values(), 101);
    }

    #[test]
    fn step_plan_is_checked_and_uses_xyce_mixed_radix_order() {
        let netlist = Netlist::parse(
            "step plan ordering\n\
             .param first=0 later=0\n\
             .step first list 1 2\n\
             .step later list 10 20 30\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let steps = step_commands(&netlist);
        let plan = engine
            .plan_step_commands_with_abort(&netlist, &steps, plan_limits(6), &NoAbort)
            .expect("six-run plan fits its explicit limit");

        assert_eq!(plan.total_runs(), 6);
        let coordinates = (0..plan.total_runs())
            .map(|index| plan.step_values(index).expect("planned coordinate exists"))
            .collect::<Vec<_>>();
        assert_eq!(
            coordinates,
            vec![
                vec![1.0, 10.0],
                vec![2.0, 10.0],
                vec![1.0, 20.0],
                vec![2.0, 20.0],
                vec![1.0, 30.0],
                vec![2.0, 30.0],
            ]
        );

        let limit_error = engine
            .plan_step_commands_with_abort(&netlist, &steps, plan_limits(5), &NoAbort)
            .expect_err("requested Cartesian count must be checked against the limit");
        let message = limit_error.to_string();
        assert!(message.contains("requests 6 run(s)"), "{message}");
        assert!(message.contains("limit 5"), "{message}");

        let zero_error = engine
            .plan_step_commands_with_abort(&netlist, &steps, plan_limits(0), &NoAbort)
            .expect_err("zero is not a usable execution limit");
        assert!(zero_error.to_string().contains("configured limit is 0"));
    }

    #[test]
    fn step_cardinality_overflow_is_rejected_without_allocation() {
        let error = checked_step_cardinality(usize::MAX, 2, 1)
            .expect_err("overflow must fail before run allocation");
        assert!(error.to_string().contains("overflows usize"));
    }

    #[test]
    fn step_plan_limits_dimensions_bindings_and_stored_values_before_copying() {
        let netlist = Netlist::parse("resource limits\n.end\n").expect("deck parses");
        let many_dimensions = (0..5)
            .map(|index| StepCommand {
                target: StepTarget::Param,
                name: format!("p{index}"),
                param_name: None,
                sweep: StepSweep::List(vec![index as Value]),
            })
            .collect::<Vec<_>>();
        let engine = Engine::new(SimulationConfig::default());
        let error = engine
            .plan_step_commands_with_abort(
                &netlist,
                &many_dimensions,
                StepPlanLimits::new(1, 4, 8, 8),
                &NoAbort,
            )
            .expect_err("many one-point dimensions must respect max_dimensions");
        assert!(error.to_string().contains("max_dimensions 4"));

        let data_netlist = Netlist::parse(
            "wide DATA row\n\
             .data wide a b c d\n\
             1 2 3 4\n\
             .enddata\n\
             .step data=wide\n\
             .end\n",
        )
        .expect("wide DATA deck parses");
        let steps = step_commands(&data_netlist);
        let binding_error = engine
            .plan_step_commands_with_abort(
                &data_netlist,
                &steps,
                StepPlanLimits::new(1, 1, 3, 4),
                &NoAbort,
            )
            .expect_err("one-row many-column DATA must respect per-run bindings");
        assert!(binding_error.to_string().contains("4 bindings per run"));

        let storage_error = engine
            .plan_step_commands_with_abort(
                &data_netlist,
                &steps,
                StepPlanLimits::new(1, 1, 4, 3),
                &NoAbort,
            )
            .expect_err("DATA cells must respect stored-value limit");
        assert!(storage_error.to_string().contains("4 stored values"));

        let scalar = [StepCommand {
            target: StepTarget::Param,
            name: "p".to_string(),
            param_name: None,
            sweep: StepSweep::List(vec![1.0, 2.0, 3.0, 4.0]),
        }];
        let scalar_error = engine
            .plan_step_commands_with_abort(
                &netlist,
                &scalar,
                StepPlanLimits::new(4, 1, 1, 3),
                &NoAbort,
            )
            .expect_err("scalar axes must be bounded before cloning");
        assert!(
            scalar_error
                .to_string()
                .contains("requests 4 stored value(s)")
        );
    }

    #[test]
    fn step_plan_canonicalizes_primary_device_parameter_aliases() {
        let netlist = Netlist::parse(
            "device aliases\n\
             V1 in 0 1\n\
             R1 in n1 10\n\
             C1 n1 n2 1u M=1\n\
             L1 n2 0 1m\n\
             .end\n",
        )
        .expect("device deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let command = |name: &str, param_name: Option<&str>| StepCommand {
            target: StepTarget::Device,
            name: name.to_string(),
            param_name: param_name.map(str::to_string),
            sweep: StepSweep::List(vec![1.0]),
        };
        let alias_pairs = [
            [command("R1", None), command("R1", Some("R"))],
            [
                command("C1", Some("CAPACITANCE")),
                command("C1", Some("VALUE")),
            ],
            [command("L1", Some("IND")), command("L1", Some("VALUE"))],
            [command("V1", None), command("V1", Some("DC"))],
        ];
        for pair in alias_pairs {
            let error = engine
                .plan_step_commands_with_abort(
                    &netlist,
                    &pair,
                    StepPlanLimits::new(1, 2, 2, 2),
                    &NoAbort,
                )
                .expect_err("aliases for one physical parameter must collide");
            assert!(
                error.to_string().contains("Duplicate .STEP target"),
                "{error}"
            );
        }

        let distinct = [command("C1", Some("C")), command("C1", Some("M"))];
        engine
            .plan_step_commands_with_abort(
                &netlist,
                &distinct,
                StepPlanLimits::new(1, 2, 2, 2),
                &NoAbort,
            )
            .expect("distinct supported capacitor parameters must remain usable");
    }

    #[test]
    fn step_plan_materializes_combined_reparse_and_ast_bindings() {
        let netlist = Netlist::parse(
            "combined step materialization\n\
             .param gain=1 bias=1\n\
             V1 out 0 {gain+bias}\n\
             R1 out 0 10\n\
             .data samples bias\n\
             10\n\
             20\n\
             .enddata\n\
             .step gain list 2\n\
             .step temp list 27\n\
             .step R1 list 100 200\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let mut steps = step_commands(&netlist);
        steps.insert(1, data_step("samples"));
        let plan = engine
            .plan_step_commands_with_abort(&netlist, &steps, plan_limits(4), &NoAbort)
            .expect("four-run plan fits");
        let run = engine
            .materialize_step_run_with_abort(&plan, 3, &NoAbort)
            .expect("selected mixed binding materializes");

        assert_eq!(run.run_index(), 3);
        assert_eq!(run.step_values(), &[2.0, 1.0, 27.0, 200.0]);
        assert_eq!(run.netlist().params.get("gain"), Some(2.0));
        assert_eq!(run.netlist().params.get("bias"), Some(20.0));
        assert_eq!(run.netlist().options.temp, Some(27.0));
        let source = run
            .netlist()
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("V1"))
            .expect("V1 exists");
        match &source.kind {
            ElementKind::VoltageSource(spec) => {
                assert_eq!(crate::engine::extract_dc_value(spec), 22.0);
            }
            other => panic!("unexpected V1 kind: {other:?}"),
        }
        let resistor = run
            .netlist()
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("R1"))
            .expect("R1 exists");
        match &resistor.kind {
            ElementKind::Resistor { value, .. } => assert_eq!(*value, 200.0),
            other => panic!("unexpected R1 kind: {other:?}"),
        }
    }

    #[test]
    fn step_plan_rejects_resolved_model_target_alias_collision() {
        let netlist = Netlist::parse(
            "model step collision\n\
             R1 out 0 RMOD L=1 W=1\n\
             .model RMOD R RSH=1\n\
             .step model RMOD RSH list 1 2\n\
             .step RMOD RSH list 3 4\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let error = engine
            .plan_step_commands_with_abort(
                &netlist,
                &step_commands(&netlist),
                plan_limits(4),
                &NoAbort,
            )
            .expect_err("syntactic aliases for one model target must collide");
        let message = error.to_string();
        assert!(message.contains("Duplicate .STEP target"), "{message}");
        assert!(message.contains("MODEL:RMOD:RSH"), "{message}");
    }

    /// A `.step param` line declares its parameter, so `vt` is the deck's own
    /// here with or without a `.param` line.
    #[test]
    fn a_parameter_named_vt_steps_beside_the_temperature() {
        for declaration in [".param vt=1.5", "* no parameter"] {
            let netlist = Netlist::parse(&format!(
                "own parameter, not the thermal voltage\n\
                 {declaration}\n\
                 R1 out 0 {{1k*vt}}\n\
                 .step param vt list 1 2\n\
                 .step temp list 25 50\n\
                 .end\n",
            ))
            .expect("deck parses");
            Engine::new(SimulationConfig::default())
                .plan_step_commands_with_abort(
                    &netlist,
                    &step_commands(&netlist),
                    plan_limits(4),
                    &NoAbort,
                )
                .unwrap_or_else(|error| panic!("{declaration}: {error}"));
        }
    }

    #[test]
    fn step_plan_rejects_data_device_collision_and_unknown_hierarchical_instance() {
        let collision = Netlist::parse(
            "data device collision\n\
             R1 out 0 10\n\
             .data samples R1:VALUE\n\
             20\n\
             .enddata\n\
             .step R1:R list 30\n\
             .end\n",
        )
        .expect("collision deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let mut steps = step_commands(&collision);
        steps.insert(0, data_step("samples"));
        let error = engine
            .plan_step_commands_with_abort(&collision, &steps, plan_limits(1), &NoAbort)
            .expect_err("DATA device override and explicit DEVICE target must collide");
        let message = error.to_string();
        assert!(message.contains("Duplicate .STEP target"), "{message}");
        assert!(message.contains("DEVICE:R1:R"), "{message}");

        let hierarchical = Netlist::parse(
            "hierarchical data device column\n\
             .data samples X1:R1:R\n\
             20\n\
             .enddata\n\
             .step data=samples\n\
             .end\n",
        )
        .expect("hierarchical-column deck parses");
        let error = engine
            .plan_step_commands_with_abort(
                &hierarchical,
                &step_commands(&hierarchical),
                plan_limits(1),
                &NoAbort,
            )
            .expect_err("a DATA column naming no instance must fail during planning");
        let message = error.to_string();
        assert!(
            message.contains("root instance 'X1' not found"),
            "{message}"
        );
    }

    fn data_row_resistance(netlist: &Netlist, name: &str) -> Value {
        let resistor = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("resistor exists");
        match &resistor.kind {
            ElementKind::Resistor { value, .. } => *value,
            other => panic!("unexpected {name} kind: {other:?}"),
        }
    }

    #[test]
    fn a_bare_data_column_steps_the_device_of_that_name_unless_a_parameter_has_it() {
        // Xyce resolves a .DATA column as a declared parameter first, then as
        // the default parameter of the device of that name, and refuses any
        // other name. Xyce 7.10 prints V(out) 0.5 and 0.75 for this deck.
        let device = Netlist::parse(
            "bare device DATA column\n\
             V1 in 0 1\n\
             R2 in out 1k\n\
             R1 out 0 1k\n\
             .data t R1\n\
             1k\n\
             3k\n\
             .enddata\n\
             .step data=t\n\
             .op\n\
             .end\n",
        )
        .expect("bare-device DATA deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let plan = engine
            .plan_step_commands_with_abort(
                &device,
                &step_commands(&device),
                plan_limits(2),
                &NoAbort,
            )
            .expect("a bare device column plans");
        let run = engine
            .materialize_step_run_with_abort(&plan, 1, &NoAbort)
            .expect("row 1 materializes");
        assert_eq!(data_row_resistance(run.netlist(), "R1"), 3000.0);
        let stepped = engine
            .step_netlists_for_command(&device, &step_commands(&device)[0], &[])
            .expect("the single-card DATA path binds the device too");
        assert_eq!(data_row_resistance(&stepped[1].1, "R1"), 3000.0);

        let parameter = Netlist::parse(
            "parameter named like a device\n\
             .param R1=1k\n\
             V1 in 0 1\n\
             R2 in out 1k\n\
             R1 out 0 {R1*2}\n\
             .data t R1\n\
             1k\n\
             3k\n\
             .enddata\n\
             .step data=t\n\
             .op\n\
             .end\n",
        )
        .expect("parameter DATA deck parses");
        let plan = engine
            .plan_step_commands_with_abort(
                &parameter,
                &step_commands(&parameter),
                plan_limits(2),
                &NoAbort,
            )
            .expect("a parameter column plans");
        let run = engine
            .materialize_step_run_with_abort(&plan, 1, &NoAbort)
            .expect("row 1 materializes");
        assert_eq!(run.netlist().params.get("R1"), Some(3000.0));

        let unknown = Netlist::parse(
            "unknown DATA column\n\
             V1 in 0 1\n\
             R1 in 0 1k\n\
             .data t foo\n\
             1k\n\
             .enddata\n\
             .step data=t\n\
             .op\n\
             .end\n",
        )
        .expect("unknown-column DATA deck parses");
        let error = engine
            .plan_step_commands_with_abort(
                &unknown,
                &step_commands(&unknown),
                plan_limits(1),
                &NoAbort,
            )
            .expect_err("a column naming nothing must be refused, not stepped silently");
        assert!(
            error
                .to_string()
                .contains("names no declared parameter and no top-level device"),
            "{error}"
        );
        let error = engine
            .step_netlists_for_command(&unknown, &step_commands(&unknown)[0], &[])
            .expect_err("the single-card DATA path refuses it too");
        assert!(error.to_string().contains("'foo'"), "{error}");
    }

    #[test]
    fn data_step_plan_materialization_does_not_rescan_all_rows() {
        let rows = (0..128)
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let deck = format!(
            "data materialization polling\n\
             .param p=0\n\
             V1 out 0 {{p}}\n\
             .data samples p\n{rows}\n\
             .enddata\n\
             .step data=samples\n\
             .end\n"
        );
        let mut netlist = Netlist::parse(&deck).expect("deck parses");
        // Isolate planner-coordinate access from the legitimate O(deck) source
        // reparse; an AST-only base should not scan all DATA rows per run.
        netlist.source_text = None;
        let engine = Engine::new(SimulationConfig::default());
        let plan = engine
            .plan_step_commands_with_abort(
                &netlist,
                &step_commands(&netlist),
                plan_limits(128),
                &NoAbort,
            )
            .expect("DATA plan builds");
        let abort = crate::abort_signal::CountingAbort::new(20);
        let run = engine
            .materialize_step_run_with_abort(&plan, 127, &abort)
            .expect("one DATA row materializes without rescanning the full table");
        assert_eq!(run.step_values(), &[127.0]);
        assert!(
            abort.count() < 20,
            "unexpectedly polled {} times",
            abort.count()
        );
    }

    #[test]
    fn step_plan_honors_typed_cancellation() {
        let netlist = Netlist::parse(
            "cancelled step plan\n\
             .param p=0\n\
             .step p list 1 2\n\
             .end\n",
        )
        .expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let steps = step_commands(&netlist);
        assert!(matches!(
            engine.plan_step_commands_with_abort(
                &netlist,
                &steps,
                plan_limits(2),
                &crate::abort_signal::ImmediateAbort,
            ),
            Err(SimulationError::Aborted)
        ));

        let delayed_abort = crate::abort_signal::CountingAbort::new(2);
        assert!(matches!(
            engine.plan_step_commands_with_abort(&netlist, &steps, plan_limits(2), &delayed_abort,),
            Err(SimulationError::Aborted)
        ));
        assert!(
            delayed_abort.count() >= 3,
            "cancellation should be observed during sweep-value generation"
        );
    }

    #[test]
    fn device_step_updates_capacitor_multiplicity_parameter() {
        let netlist = Netlist::parse(
            "\
capacitor m step
V1 in 0 0
C3 in 0 C=32u M=1.25
.STEP C3:M 1.25 2.5 1.25
.END
",
        )
        .expect("deck parses");
        let step = first_step_command(&netlist);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });

        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[2.5])
            .expect("capacitor multiplicity step materializes");
        let stepped_netlist = &stepped[0].1;
        let capacitance = engine
            .resolved_capacitor_value(stepped_netlist, "C3")
            .expect("capacitance resolves")
            .expect("C3 exists");

        assert!(
            (capacitance - 80.0e-6).abs() < 1.0e-18,
            "resolved capacitance {capacitance}"
        );
    }

    #[test]
    fn device_step_capacitor_value_replaces_existing_alias() {
        let netlist = Netlist::parse(
            "\
capacitor value alias step
V1 in 0 0
C3 in 0 C=32u M=2
.STEP C3:VALUE 16u 16u 1u
.END
",
        )
        .expect("deck parses");
        let step = first_step_command(&netlist);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });

        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[16.0e-6])
            .expect("capacitor value step materializes");
        let stepped_netlist = &stepped[0].1;
        let capacitance = engine
            .resolved_capacitor_value(stepped_netlist, "C3")
            .expect("capacitance resolves")
            .expect("C3 exists");

        assert!(
            (capacitance - 32.0e-6).abs() < 1.0e-18,
            "resolved capacitance {capacitance}"
        );
    }

    #[test]
    fn current_steps_scale_levels_once_and_leave_time_and_phase_unscaled() {
        for m in [0., 1., 4.] {
            for (field, index) in [
                ("", 0),
                (":AC", 1),
                (":V0", 2),
                (":VA", 3),
                (":FREQ", 4),
                (":ACPHASE", 5),
            ] {
                let deck = Netlist::parse(&format!(
                    "current step\nI1 0 out DC 1 AC 1 SIN(1 1 1) M={m}\nR1 out 0 1\n.step I1{field} list 2 3\n.op\n.end"
                )).unwrap();
                let runs = Engine::default()
                    .step_netlists_for_command(&deck, first_step_command(&deck), &[2., 3.])
                    .unwrap();
                assert_eq!(runs.len(), 2);
                for (level, run) in runs {
                    let ElementKind::CurrentSource(SourceSpec::DcAcTransient {
                        dc_value,
                        ac_magnitude,
                        ac_phase,
                        transient,
                    }) = &run.elements[0].kind
                    else {
                        panic!("combined current source")
                    };
                    let SourceSpec::Sin {
                        offset,
                        amplitude,
                        frequency,
                        ..
                    } = transient.as_ref()
                    else {
                        panic!("sine waveform")
                    };
                    let mut expected = [m, m, m, m, 1., 0.];
                    expected[index] = match index {
                        4 => level,
                        5 => level.to_radians(),
                        _ => level * m,
                    };
                    assert_eq!(
                        [
                            *dc_value,
                            *ac_magnitude,
                            *offset,
                            *amplitude,
                            *frequency,
                            *ac_phase
                        ],
                        expected,
                        "{field} M={m}"
                    );
                }
            }
        }
    }

    #[test]
    fn device_step_updates_sin_source_amplitude() {
        let netlist = Netlist::parse(
            "\
sin amplitude source step
VS1 out 0 SIN(0 1 1k 0 0)
.STEP VS1:VA 2 2 1
.END
",
        )
        .expect("deck parses");
        let step = first_step_command(&netlist);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });

        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[2.0])
            .expect("SIN amplitude step materializes");
        let source = stepped[0]
            .1
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("VS1"))
            .expect("stepped source exists");

        match &source.kind {
            ElementKind::VoltageSource(SourceSpec::Sin { amplitude, .. }) => {
                assert!((*amplitude - 2.0).abs() < 1.0e-15);
            }
            other => panic!("unexpected stepped source kind: {other:?}"),
        }
    }

    #[test]
    fn device_step_accepts_xyce_v0_alias_for_sin_source_offset() {
        let netlist = Netlist::parse(
            "\
sin offset source step
VS1 out 0 SIN(0 1 1k 0 0)
.STEP VS1:V0 -0.25 -0.25 -0.25
.END
",
        )
        .expect("deck parses");
        let step = first_step_command(&netlist);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });

        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[-0.25])
            .expect("Xyce V0 SIN offset step materializes");
        let source = stepped[0]
            .1
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("VS1"))
            .expect("stepped source exists");

        match &source.kind {
            ElementKind::VoltageSource(SourceSpec::Sin { offset, .. }) => {
                assert!((*offset + 0.25).abs() < 1.0e-15);
            }
            other => panic!("unexpected stepped source kind: {other:?}"),
        }
    }

    #[test]
    fn device_step_updates_wrapped_sin_source_phase_in_degrees() {
        let netlist = Netlist::parse(
            "\
wrapped sin phase source step
I1 out 0 DC 0 SIN(0 1 1k 0 0 0)
.STEP I1:PHASE 90 90 1
.END
",
        )
        .expect("deck parses");
        let step = first_step_command(&netlist);
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });

        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[90.0])
            .expect("wrapped SIN phase step materializes");
        let source = stepped[0]
            .1
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("I1"))
            .expect("stepped source exists");

        match &source.kind {
            ElementKind::CurrentSource(SourceSpec::DcTransient { transient, .. }) => {
                match transient.as_ref() {
                    SourceSpec::Sin { phase, .. } => {
                        assert!((*phase - std::f64::consts::FRAC_PI_2).abs() < 1.0e-15);
                    }
                    other => panic!("unexpected transient source kind: {other:?}"),
                }
            }
            other => panic!("unexpected stepped source kind: {other:?}"),
        }
    }

    #[test]
    fn ac_waveform_steps_preserve_implicit_bias_and_excitation() {
        let mut spec = SourceSpec::Sin {
            offset: 0.65,
            amplitude: 0.05,
            frequency: 1e3,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
        }
        .with_ac(2.0, 0.25);
        Engine::set_sin_source_parameter(&mut spec, "PHASE", 90.0).unwrap();
        assert!((crate::engine::extract_dc_value(&spec) - 0.70).abs() < 1e-15);
        Engine::set_source_dc_value(&mut spec, -0.2).unwrap();
        assert_eq!(crate::engine::extract_dc_value(&spec), -0.2);
        assert_eq!(crate::engine::extract_ac_value(&spec), (2.0, 0.25));
        assert!(matches!(spec, SourceSpec::DcAcTransient { transient, .. }
            if matches!(transient.as_ref(), SourceSpec::Sin { phase, .. }
                if (*phase - std::f64::consts::FRAC_PI_2).abs() < 1e-15)));
    }

    #[test]
    fn device_and_model_steps_keep_inner_dc_parameters_live() {
        let engine = Engine::default();
        for (element, target) in [
            ("R1 in out 33", "R1"),
            (
                "R1 in out rm L=1u W=1u\n.model rm R(RSH=33)",
                "model rm RSH",
            ),
            ("R1 in out rm L=1u W=1u\n.model rm R(RSH=33)", "rm:RSH"),
            (
                "X1 in out cell\n.subckt cell a b\nR1 a b 33\n.ends",
                "X1:R1:R",
            ),
        ] {
            let deck = Netlist::parse(&format!(
                "Nested sweep\n.param p=0.1\nV1 in 0 {{p}}\n{element}\nR2 out 0 1k\n\
                 .step {target} list 1k 2k\n.dc p 1 3 1\n.end"
            ))
            .unwrap();
            let steps = step_commands(&deck);
            let plan = engine
                .plan_step_commands_with_abort(&deck, &steps, plan_limits(2), &NoAbort)
                .unwrap();
            let single = engine
                .step_netlists_for_command(&deck, &steps[0], &[1000., 2000.])
                .unwrap();
            for (index, (r, single)) in single.iter().enumerate() {
                let run = engine
                    .materialize_step_run_with_abort(&plan, index, &NoAbort)
                    .unwrap();
                for point in [single, run.netlist()] {
                    let sweep = engine.run_dc_sweep(point, "p", 1., 3., 1.).unwrap();
                    assert_eq!(sweep.len(), 3);
                    for (p, solved) in sweep {
                        let observed = solved.try_voltage_named("out").unwrap();
                        let expected = p * 1000. / (r + 1000.);
                        assert!(
                            (observed - expected).abs() < 1e-10,
                            "{target}={r}, p={p}: {observed} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hierarchical_device_step_specializes_only_the_qualified_instance_path() {
        let netlist = Netlist::parse(
            "\
hierarchical device step
V1 a 0 0
V2 b 0 0
XTOPA a WRAP
XTOPB b WRAP
.SUBCKT LEAF p
RLOCAL p 0 1k
.ENDS LEAF
.SUBCKT WRAP p
XINNER p LEAF
.ENDS WRAP
.STEP XTOPA:XINNER:RLOCAL:R 2k 2k 1
.END
",
        )
        .expect("hierarchical step deck parses");
        let step = first_step_command(&netlist);
        assert_eq!(step.target, StepTarget::Device);
        assert_eq!(step.name, "XTOPA:XINNER:RLOCAL");
        assert_eq!(step.param_name.as_deref(), Some("R"));

        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..SimulationConfig::default()
        });
        let stepped = engine
            .step_netlists_for_command(&netlist, step, &[2.0e3])
            .expect("hierarchical step materializes");
        let flattened = crate::netlist::flatten_netlist_with_models(&stepped[0].1)
            .expect("specialized hierarchy flattens");
        let resistance = |name: &str| {
            flattened
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case(name))
                .and_then(|element| match &element.kind {
                    ElementKind::Resistor { value, .. } => Some(*value),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("flattened resistor '{name}' exists"))
        };
        assert_eq!(resistance("XTOPA.XINNER.RLOCAL"), 2.0e3);
        assert_eq!(resistance("XTOPB.XINNER.RLOCAL"), 1.0e3);
        assert_eq!(stepped[0].1.source_text, netlist.source_text);
        assert_eq!(
            stepped[0]
                .1
                .ast_overlay()
                .device_parameters
                .get(&("XTOPA:XINNER:RLOCAL".into(), "R".into())),
            Some(&2.0e3)
        );
    }

    #[test]
    fn hierarchical_device_step_rejects_empty_path_components() {
        let error = Netlist::parse(
            "\
malformed hierarchical device step
R1 1 0 1k
.STEP X1::R1:R 1k 2k 1k
.END
",
        )
        .expect_err("empty hierarchy path component must fail parsing");
        assert!(error.to_string().contains("device[:child...]:param"));
    }
}
