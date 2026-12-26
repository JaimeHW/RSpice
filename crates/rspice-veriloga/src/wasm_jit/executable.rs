//! Dense, validated solver lookup table for one emitted model module.

use crate::codegen::CompiledModel;
use crate::device::SetupValue;
use crate::jit::model_plan::NativeAssignmentCoverage;
#[cfg(target_arch = "wasm32")]
use crate::vm::VmError;

use super::{
    WasmJitError, WasmJitModelArtifact, WasmJitNoiseMetadata, WasmJitResult, WasmJitValueRole,
};

// Only the browser runs a setup entry; a host build checks the emitted module.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WasmJitExecutableEntry {
    ParameterDefault(usize),
    StaticCondition(usize),
    StampValue(usize),
    LimiterCorrection(usize),
    Jacobian { stamp: usize, entry: usize },
    ReactiveJacobian { stamp: usize, entry: usize },
    NoisePsd(usize),
    NoiseExponent(usize),
    NoiseGain { source: usize, injection: usize },
    Setup(SetupValue),
}

/// O(1) semantic-entry lookup retained by every device instance.
///
/// Generated module bytes remain worker-cache state; the solver retains only
/// authenticated cache/export identities and never reparses a module in its
/// hot path. Only the browser dispatches through it; a host build looks up
/// exports in its tests.
#[derive(Debug)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) struct WasmJitExecutable {
    one_step_dae_split_safe: bool,
    #[cfg_attr(
        not(all(not(feature = "native"), target_arch = "wasm32")),
        allow(dead_code)
    )]
    periodic_frame_defect: Option<crate::jit::model_plan::PeriodicFrameDefect>,
    #[cfg_attr(
        not(all(not(feature = "native"), target_arch = "wasm32")),
        allow(dead_code)
    )]
    nonzero_jacobians: Vec<Vec<usize>>,
    #[cfg(all(not(feature = "native"), target_arch = "wasm32"))]
    pub(crate) jacobian_dependencies: crate::device::linear::JacobianDependencies,
    cache_key: String,
    assignment_coverage: NativeAssignmentCoverage,
    /// The module assignment pass, when it has steps to run.
    assignment_export: Option<String>,
    /// The CFG route's assignment pass, run once between the assignment pass
    /// and the first value entry that reads one of its slots.
    prelude_export: Option<String>,
    /// How many slots that pass publishes, which is what the context array has
    /// to hold before any of it runs.
    prelude_slots: usize,
    post_assignment_export: Option<String>,
    /// Whole-model drivers, absent when the shared contribution-ordering rule
    /// forbids fusing this model.
    evaluation_kernel_export: Option<String>,
    stamp_kernel_export: Option<String>,
    parameter_defaults: Vec<Option<String>>,
    static_conditions: Vec<Option<String>>,
    stamp_values: Vec<String>,
    limiter_corrections: Vec<Option<String>>,
    jacobians: Vec<Vec<String>>,
    reactive_jacobians: Vec<Vec<String>>,
    noise_psd: Vec<String>,
    noise_exponents: Vec<Option<String>>,
    /// Why the noise replay or the gains could not be compiled; there are
    /// then no gain rows.
    noise_refused: Option<String>,
    /// The noise replay, when a gain reads a variable.
    noise_replay_export: Option<String>,
    noise_gains: Vec<Vec<String>>,
    noise_metadata: WasmJitNoiseMetadata,
    declarations_export: Option<String>,
    initialization_export: Option<String>,
    parameter_constraints: Vec<Vec<String>>,
    equation_abstols: Vec<Option<String>>,
    operator_operands: Vec<String>,
    /// The module publishing the named variables, compiled when they are
    /// first read back.
    #[cfg(target_arch = "wasm32")]
    observation: std::sync::OnceLock<Result<super::WasmJitObservation, String>>,
}

impl WasmJitExecutable {
    /// Two readers. In production, device construction selects this backend's
    /// answer exactly when the native backend is absent and the build is the
    /// wasm one; a host build asks the canonical artifact instead and would
    /// carry this unused. The charge proof also compares it against the native
    /// image, which needs both backends at once and so is a host test.
    #[cfg(any(
        all(not(feature = "native"), target_arch = "wasm32"),
        all(test, feature = "native")
    ))]
    pub(crate) fn one_step_dae_split_safe(&self) -> bool {
        self.one_step_dae_split_safe
    }

    /// The operator derivative, if any, this code evaluates without the
    /// column a periodic frame needs (see
    /// `NativeModelPlan::untagged_carried_derivative`).
    #[cfg(all(not(feature = "native"), target_arch = "wasm32"))]
    pub(crate) fn periodic_frame_defect(
        &self,
    ) -> Option<crate::jit::model_plan::PeriodicFrameDefect> {
        self.periodic_frame_defect
    }

    /// The Jacobian entries this code can find other than zero (see
    /// `NativeModelPlan::nonzero_jacobians`).
    #[cfg(all(not(feature = "native"), target_arch = "wasm32"))]
    pub(crate) fn nonzero_jacobians(&self) -> &[Vec<usize>] {
        &self.nonzero_jacobians
    }

    pub(crate) fn from_artifact(
        model: &CompiledModel,
        artifact: &WasmJitModelArtifact,
    ) -> WasmJitResult<Self> {
        let mut executable = Self {
            one_step_dae_split_safe: artifact.one_step_dae_split_safe,
            periodic_frame_defect: artifact.periodic_frame_defect,
            nonzero_jacobians: artifact.nonzero_jacobians.clone(),
            #[cfg(all(not(feature = "native"), target_arch = "wasm32"))]
            jacobian_dependencies: artifact.jacobian_dependencies.clone(),
            cache_key: artifact.cache_key().to_owned(),
            assignment_coverage: artifact.assignment_coverage,
            assignment_export: artifact.assignment_export().map(str::to_owned),
            prelude_export: artifact.prelude_export().map(str::to_owned),
            prelude_slots: artifact.prelude_slots(),
            post_assignment_export: artifact.post_assignment_export().map(str::to_owned),
            evaluation_kernel_export: artifact.evaluation_kernel_export().map(str::to_owned),
            stamp_kernel_export: artifact.stamp_kernel_export().map(str::to_owned),
            parameter_defaults: vec![None; model.parameters.len()],
            static_conditions: vec![None; model.stamp_programs.len()],
            stamp_values: vec![String::new(); model.stamp_programs.len()],
            limiter_corrections: vec![None; model.stamp_programs.len()],
            jacobians: model
                .stamp_programs
                .iter()
                .map(|stamp| vec![String::new(); stamp.jacobian_programs.len()])
                .collect(),
            reactive_jacobians: model
                .stamp_programs
                .iter()
                .map(|stamp| vec![String::new(); stamp.reactive_jacobians.len()])
                .collect(),
            noise_psd: vec![String::new(); model.noise_sources.len()],
            noise_exponents: vec![None; model.noise_sources.len()],
            noise_refused: artifact.noise_refused().map(str::to_owned),
            noise_replay_export: artifact.noise_replay_export().map(str::to_owned),
            noise_gains: if artifact.noise_refused().is_some() {
                Vec::new()
            } else {
                model
                    .noise_sources
                    .iter()
                    .map(|source| vec![String::new(); source.injections.len()])
                    .collect()
            },
            noise_metadata: artifact.noise_metadata().clone(),
            declarations_export: artifact.declarations_export().map(str::to_owned),
            initialization_export: artifact.initialization_export().map(str::to_owned),
            parameter_constraints: model
                .parameters
                .iter()
                .map(|parameter| vec![String::new(); parameter.constraint_programs().count()])
                .collect(),
            equation_abstols: vec![None; model.branch_sources.len()],
            operator_operands: vec![String::new(); crate::device::parameter_operands(model).len()],
            #[cfg(target_arch = "wasm32")]
            observation: Default::default(),
        };

        for entry in artifact.entries() {
            let name = entry.export_name();
            match entry.role() {
                WasmJitValueRole::Assignment { .. }
                | WasmJitValueRole::Prelude
                | WasmJitValueRole::NoiseMetadata => {}
                WasmJitValueRole::ParameterDefault { parameter_index } => set_optional(
                    &mut executable.parameter_defaults,
                    *parameter_index,
                    name,
                    "parameter-default",
                )?,
                WasmJitValueRole::StaticCondition { stamp_index } => set_optional(
                    &mut executable.static_conditions,
                    *stamp_index,
                    name,
                    "static-condition",
                )?,
                WasmJitValueRole::StampValue { stamp_index } => set_required(
                    &mut executable.stamp_values,
                    *stamp_index,
                    name,
                    "stamp-value",
                )?,
                WasmJitValueRole::LimiterCorrection { stamp_index } => set_optional(
                    &mut executable.limiter_corrections,
                    *stamp_index,
                    name,
                    "limiter-correction",
                )?,
                WasmJitValueRole::Jacobian {
                    stamp_index,
                    entry_index,
                } => set_nested_required(
                    &mut executable.jacobians,
                    *stamp_index,
                    *entry_index,
                    name,
                    "Jacobian",
                )?,
                WasmJitValueRole::ReactiveJacobian {
                    stamp_index,
                    entry_index,
                } => set_nested_required(
                    &mut executable.reactive_jacobians,
                    *stamp_index,
                    *entry_index,
                    name,
                    "reactive-Jacobian",
                )?,
                WasmJitValueRole::NoisePowerSpectralDensity { noise_index } => {
                    set_required(&mut executable.noise_psd, *noise_index, name, "noise-PSD")?
                }
                WasmJitValueRole::NoiseExponent { noise_index } => set_optional(
                    &mut executable.noise_exponents,
                    *noise_index,
                    name,
                    "noise-exponent",
                )?,
                WasmJitValueRole::NoiseGain {
                    noise_index,
                    injection_index,
                } => set_nested_required(
                    &mut executable.noise_gains,
                    *noise_index,
                    *injection_index,
                    name,
                    "noise-gain",
                )?,
                WasmJitValueRole::ParameterConstraint {
                    parameter_index,
                    constraint_index,
                } => set_nested_required(
                    &mut executable.parameter_constraints,
                    *parameter_index,
                    *constraint_index,
                    name,
                    "parameter-constraint",
                )?,
                WasmJitValueRole::EquationAbstol { source_index } => set_optional(
                    &mut executable.equation_abstols,
                    *source_index,
                    name,
                    "equation-tolerance",
                )?,
                WasmJitValueRole::OperatorOperand { operand_index } => set_required(
                    &mut executable.operator_operands,
                    *operand_index,
                    name,
                    "operator-operand",
                )?,
            }
        }

        for (index, parameter) in model.parameters.iter().enumerate() {
            require_optional_shape(
                &executable.parameter_defaults,
                index,
                parameter.default_program.is_some(),
                "parameter-default",
            )?;
        }
        for (stamp, program) in model.stamp_programs.iter().enumerate() {
            require_optional_shape(
                &executable.limiter_corrections,
                stamp,
                program.limiter_correction.is_some(),
                "limiter-correction",
            )?;
            require_optional_shape(
                &executable.static_conditions,
                stamp,
                program.static_condition.is_some(),
                "static-condition",
            )?;
        }
        require_complete(&executable.stamp_values, "stamp-value")?;
        for entries in &executable.jacobians {
            require_complete(entries, "Jacobian")?;
        }
        for entries in &executable.reactive_jacobians {
            require_complete(entries, "reactive-Jacobian")?;
        }
        require_complete(&executable.noise_psd, "noise-PSD")?;
        for entries in &executable.noise_gains {
            require_complete(entries, "noise-gain")?;
        }
        for entries in &executable.parameter_constraints {
            require_complete(entries, "parameter-constraint")?;
        }
        require_complete(&executable.operator_operands, "operator-operand")?;
        for (index, source) in model.branch_sources.iter().enumerate() {
            require_optional_shape(
                &executable.equation_abstols,
                index,
                source.equation_abstol.is_some(),
                "equation-tolerance",
            )?;
        }
        for (index, source) in model.noise_sources.iter().enumerate() {
            require_optional_shape(
                &executable.noise_exponents,
                index,
                source.exponent_program.is_some(),
                "noise-exponent",
            )?;
        }
        Ok(executable)
    }

    /// Whether evaluation already published every declared variable. This is
    /// a property of assignment liveness, independent of prelude exports.
    pub(crate) fn publishes_observable_variables(&self) -> bool {
        self.assignment_coverage == NativeAssignmentCoverage::ObservableVariables
    }

    pub(crate) fn export(&self, entry: WasmJitExecutableEntry) -> Option<&str> {
        match entry {
            WasmJitExecutableEntry::ParameterDefault(index) => {
                self.parameter_defaults.get(index)?.as_deref()
            }
            WasmJitExecutableEntry::StaticCondition(index) => {
                self.static_conditions.get(index)?.as_deref()
            }
            WasmJitExecutableEntry::StampValue(index) => nonempty(self.stamp_values.get(index)?),
            WasmJitExecutableEntry::LimiterCorrection(index) => {
                self.limiter_corrections.get(index)?.as_deref()
            }
            WasmJitExecutableEntry::Jacobian { stamp, entry } => {
                nonempty(self.jacobians.get(stamp)?.get(entry)?)
            }
            WasmJitExecutableEntry::ReactiveJacobian { stamp, entry } => {
                nonempty(self.reactive_jacobians.get(stamp)?.get(entry)?)
            }
            WasmJitExecutableEntry::NoisePsd(index) => nonempty(self.noise_psd.get(index)?),
            WasmJitExecutableEntry::NoiseExponent(index) => {
                self.noise_exponents.get(index)?.as_deref()
            }
            WasmJitExecutableEntry::NoiseGain { source, injection } => {
                nonempty(self.noise_gains.get(source)?.get(injection)?)
            }
            WasmJitExecutableEntry::Setup(SetupValue::Constraint { parameter, program }) => {
                nonempty(self.parameter_constraints.get(parameter)?.get(program)?)
            }
            WasmJitExecutableEntry::Setup(SetupValue::EquationAbstol(source)) => {
                self.equation_abstols.get(source)?.as_deref()
            }
            WasmJitExecutableEntry::Setup(SetupValue::Operand(operand)) => {
                nonempty(self.operator_operands.get(operand)?)
            }
        }
    }
}

fn index(value: u32, label: &str) -> WasmJitResult<usize> {
    usize::try_from(value)
        .map_err(|_| WasmJitError::Contract(format!("{label} index exceeds this runtime")))
}

fn set_optional(
    slots: &mut [Option<String>],
    raw_index: u32,
    name: &str,
    label: &str,
) -> WasmJitResult<()> {
    let index = index(raw_index, label)?;
    let slot = slots.get_mut(index).ok_or_else(|| {
        WasmJitError::Contract(format!(
            "{label} export index {index} is outside model shape"
        ))
    })?;
    if slot.is_some() {
        return Err(WasmJitError::Contract(format!(
            "duplicate {label} export index {index}"
        )));
    }
    *slot = Some(name.to_owned());
    Ok(())
}

fn set_required(
    slots: &mut [String],
    raw_index: u32,
    name: &str,
    label: &str,
) -> WasmJitResult<()> {
    let index = index(raw_index, label)?;
    let slot = slots.get_mut(index).ok_or_else(|| {
        WasmJitError::Contract(format!(
            "{label} export index {index} is outside model shape"
        ))
    })?;
    if !slot.is_empty() {
        return Err(WasmJitError::Contract(format!(
            "duplicate {label} export index {index}"
        )));
    }
    *slot = name.to_owned();
    Ok(())
}

fn set_nested_required(
    slots: &mut [Vec<String>],
    raw_outer: u32,
    raw_inner: u32,
    name: &str,
    label: &str,
) -> WasmJitResult<()> {
    let outer = index(raw_outer, label)?;
    let inner = index(raw_inner, label)?;
    let entries = slots.get_mut(outer).ok_or_else(|| {
        WasmJitError::Contract(format!(
            "{label} stamp index {outer} is outside model shape"
        ))
    })?;
    set_required(entries, raw_inner, name, label).map_err(|error| match error {
        WasmJitError::Contract(detail) => {
            WasmJitError::Contract(format!("{label} stamp {outer}, entry {inner}: {detail}"))
        }
        other => other,
    })
}

fn require_optional_shape(
    slots: &[Option<String>],
    index: usize,
    expected: bool,
    label: &str,
) -> WasmJitResult<()> {
    let present = slots.get(index).is_some_and(Option::is_some);
    if present == expected {
        Ok(())
    } else {
        Err(WasmJitError::Contract(format!(
            "{label} export presence at index {index} does not match model shape"
        )))
    }
}

fn require_complete(slots: &[String], label: &str) -> WasmJitResult<()> {
    if let Some(index) = slots.iter().position(String::is_empty) {
        Err(WasmJitError::Contract(format!(
            "missing {label} export at index {index}"
        )))
    } else {
        Ok(())
    }
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

#[cfg(target_arch = "wasm32")]
impl WasmJitExecutable {
    pub(crate) fn run_entry(
        &self,
        entry: WasmJitExecutableEntry,
        context: &mut crate::vm::VmContext,
    ) -> Result<f64, String> {
        let export = self
            .export(entry)
            .ok_or_else(|| format!("model module is missing semantic entry {entry:?}"))?;
        self.dispatch(export, context).map(|frame| frame.result)
    }

    /// Run the module assignment pass. A module whose pass has no steps emits
    /// no kernel for it and this is a no-op.
    pub(crate) fn run_assignments(&self, context: &mut crate::vm::VmContext) -> Result<(), String> {
        let Some(export) = self.assignment_export.as_deref() else {
            return Ok(());
        };
        self.dispatch(export, context).map(|_| ())
    }

    /// Run the CFG route's assignment pass, which publishes every value entry's
    /// output into a prelude slot. A postfix plan has none and this is a no-op.
    pub(crate) fn run_prelude(&self, context: &mut crate::vm::VmContext) -> Result<(), String> {
        let Some(export) = self.prelude_export.as_deref() else {
            return Ok(());
        };
        self.dispatch(export, context).map(|_| ())
    }

    /// Run the assignment pass and every stamp value in one dispatch, plus
    /// every Jacobian entry when the caller supplies somewhere to put them.
    ///
    /// Supplying `jacobians` is what selects the stamp driver over the
    /// evaluation driver. Returns `Ok(false)` when this model cannot fuse,
    /// leaving the caller on the per-entry path. Both the activation mirror
    /// and the Jacobian array come from the caller because they are per
    /// instance rather than per model.
    pub(crate) fn run_fused_kernel(
        &self,
        context: &mut crate::vm::VmContext,
        program_active: &[u8],
        jacobians: Option<&mut [f64]>,
    ) -> Result<bool, String> {
        let with_jacobians = jacobians.is_some();
        let export = if with_jacobians {
            self.stamp_kernel_export.as_deref()
        } else {
            self.evaluation_kernel_export.as_deref()
        };
        let Some(export) = export else {
            return Ok(false);
        };
        self.dispatch_kernel(export, context, program_active, jacobians)
            .map(|()| true)
    }

    pub(crate) fn evaluation_kernel_is_eligible(&self) -> bool {
        self.evaluation_kernel_export.is_some()
    }

    pub(crate) fn stamp_kernel_is_eligible(&self) -> bool {
        self.stamp_kernel_export.is_some()
    }

    pub(crate) fn run_post_assignments(
        &self,
        context: &mut crate::vm::VmContext,
    ) -> Result<(), String> {
        let Some(export) = self.post_assignment_export.as_deref() else {
            return Ok(());
        };
        self.dispatch(export, context).map(|_| ())
    }

    /// Run one cold pre-simulation phase. A module without that phase has no
    /// export for it and this is a no-op.
    pub(crate) fn run_initialization(
        &self,
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
        context: &mut crate::vm::VmContext,
    ) -> Result<(), VmError> {
        use rspice_veriloga_runtime::AnalogEvaluationPhase;
        let export = match phase {
            AnalogEvaluationPhase::Declarations => &self.declarations_export,
            _ => &self.initialization_export,
        };
        let Some(export) = export.as_deref() else {
            return Ok(());
        };
        self.dispatch_setup(export, context).map(|_| ())
    }

    /// The value `value` configures an instance with.
    pub(crate) fn run_setup_value(
        &self,
        value: SetupValue,
        context: &mut crate::vm::VmContext,
    ) -> Result<f64, VmError> {
        let export = self
            .export(WasmJitExecutableEntry::Setup(value))
            .ok_or_else(|| VmError::WasmJit(format!("missing setup entry {value:?}")))?;
        self.dispatch_setup(export, context)
            .map(|frame| frame.result)
    }

    /// Publish every named variable of `model`, whose module this is, from
    /// the inputs the last evaluation left in `context`.
    pub(crate) fn observe(
        &self,
        model: &CompiledModel,
        artifact: &crate::canonical_ir::CanonicalIrArtifact,
        context: &mut crate::vm::VmContext,
    ) -> Result<(), VmError> {
        let observation = self
            .observation
            .get_or_init(|| {
                super::WasmJitObservation::compile(model, artifact)
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(|error| VmError::WasmJit(error.clone()))?;
        let frame = evaluation_frame(context).map_err(VmError::WasmJit)?;
        run_frame("observation", context, frame, |offset| {
            observation.call(offset)
        })
        .map(|_| ())
    }

    /// Why the module's noise replay or gains could not be compiled, if so.
    pub(crate) fn noise_refused(&self) -> Option<&str> {
        self.noise_refused.as_deref()
    }

    /// The module's grouped-noise metadata entry.
    pub(crate) fn noise_metadata(&self) -> &WasmJitNoiseMetadata {
        &self.noise_metadata
    }

    /// Run the noise replay into the context's variables. A module whose
    /// gains read no variable has none and this is a no-op.
    pub(crate) fn run_noise_replay(
        &self,
        context: &mut crate::vm::VmContext,
    ) -> Result<(), String> {
        let Some(export) = self.noise_replay_export.as_deref() else {
            return Ok(());
        };
        self.dispatch(export, context).map(|_| ())
    }

    /// Run the grouped-noise metadata with `variables` as the variable array:
    /// the caller sized it to hold the outputs past the module's variables.
    pub(crate) fn run_noise_metadata(
        &self,
        context: &mut crate::vm::VmContext,
        variables: &mut Vec<f64>,
    ) -> Result<(), String> {
        let WasmJitNoiseMetadata::Compiled { export, .. } = &self.noise_metadata else {
            return Err("model module has no compiled noise metadata".to_owned());
        };
        std::mem::swap(&mut *context.variables, variables);
        let result = self.dispatch(export, context).map(|_| ());
        std::mem::swap(&mut *context.variables, variables);
        result
    }

    /// Dispatch a fused driver, additionally publishing the per-instance
    /// activation and Jacobian capabilities into the frame.
    fn dispatch_kernel(
        &self,
        export: &str,
        context: &mut crate::vm::VmContext,
        program_active: &[u8],
        jacobians: Option<&mut [f64]>,
    ) -> Result<(), String> {
        self.ensure_prelude_slots(context);
        let mut frame = evaluation_frame(context)?;
        (frame.program_active_ptr, frame.program_active_len) = slice_capability(program_active)?;
        if let Some(jacobians) = jacobians {
            (frame.jacobians_ptr, frame.jacobians_len) = slice_capability(jacobians)?;
        }
        self.dispatch_frame(export, context, frame)
            .map(|_| ())
            .map_err(evaluation_error)
    }

    /// Give the context room for every slot this module's prelude publishes.
    ///
    /// The wasm frame carries the array as a capability, so it has to be the
    /// right length before the frame is built rather than before the call.
    /// Zero-length for every postfix plan, which leaves the frame's slot
    /// capability null exactly as it was.
    fn ensure_prelude_slots(&self, context: &mut crate::vm::VmContext) {
        if context.prelude_slots.len() < self.prelude_slots {
            context.prelude_slots.resize(self.prelude_slots, 0.0);
        }
    }

    fn dispatch(
        &self,
        export: &str,
        context: &mut crate::vm::VmContext,
    ) -> Result<super::WasmJitEvalFrame, String> {
        self.dispatch_setup(export, context)
            .map_err(evaluation_error)
    }

    /// [`Self::dispatch`] for an entry that configures the instance, whose
    /// caller reports the model's refusal and not the browser JIT's.
    fn dispatch_setup(
        &self,
        export: &str,
        context: &mut crate::vm::VmContext,
    ) -> Result<super::WasmJitEvalFrame, VmError> {
        self.ensure_prelude_slots(context);
        let frame = evaluation_frame(context).map_err(VmError::WasmJit)?;
        self.dispatch_frame(export, context, frame)
    }

    fn dispatch_frame(
        &self,
        export: &str,
        context: &mut crate::vm::VmContext,
        frame: super::WasmJitEvalFrame,
    ) -> Result<super::WasmJitEvalFrame, VmError> {
        run_frame(export, context, frame, |offset| {
            super::dispatch_model_entry(&self.cache_key, export, offset)
        })
    }
}

/// Run `call` on `frame` with `context` in the runtime session, and answer
/// the frame it left. `export` names what ran in an error.
#[cfg(target_arch = "wasm32")]
fn run_frame(
    export: &str,
    context: &mut crate::vm::VmContext,
    frame: super::WasmJitEvalFrame,
    call: impl FnOnce(u32) -> Result<i32, String>,
) -> Result<super::WasmJitEvalFrame, VmError> {
    let mut dispatch_frame = super::abi::WasmJitDispatchFrame::new(frame);
    let frame_offset =
        pointer_offset((&mut dispatch_frame.frame as *mut super::WasmJitEvalFrame).cast())
            .map_err(VmError::WasmJit)?;
    let session = super::WasmJitRuntimeSession::checkout(context);
    let (dispatch, mut session) =
        super::with_runtime_session(frame_offset, session, || call(frame_offset));
    let helper_error = session.take_error().map(VmError::WasmJit);
    let refusal = session.take_refusal();
    session.release(context);

    let status = dispatch.flatten().map_err(VmError::WasmJit)?;
    if let Some(error) = helper_error.or(refusal) {
        return Err(error);
    }
    if status != super::WASM_JIT_STATUS_OK {
        return Err(VmError::WasmJit(format!(
            "secondary module export '{export}' returned status {status}"
        )));
    }
    if dispatch_frame.frame.error_status != super::WASM_JIT_STATUS_OK {
        return Err(VmError::WasmJit(format!(
            "secondary module export '{export}' recorded runtime status {}",
            dispatch_frame.frame.error_status
        )));
    }
    Ok(dispatch_frame.frame)
}

/// What an evaluation reports of `error`, which its caller words as the
/// browser JIT's own.
#[cfg(target_arch = "wasm32")]
fn evaluation_error(error: VmError) -> String {
    match error {
        VmError::WasmJit(message) => message,
        refusal => refusal.to_string(),
    }
}

#[cfg(target_arch = "wasm32")]
fn evaluation_frame(context: &crate::vm::VmContext) -> Result<super::WasmJitEvalFrame, String> {
    let (parameters_ptr, parameters_len) = slice_capability(&context.parameters)?;
    let (parameter_given_ptr, parameter_given_len) = slice_capability(&context.param_given)?;
    let (port_connected_ptr, port_connected_len) = slice_capability(&context.port_connected)?;
    let (terminal_voltages_ptr, terminal_voltages_len) = slice_capability(&context.voltages)?;
    let (internal_voltages_ptr, internal_voltages_len) =
        slice_capability(&context.internal_voltages)?;
    let current_pairs = unsafe {
        std::slice::from_raw_parts(
            context.terminal_pair_currents_ptr(),
            context.terminal_pair_currents_len(),
        )
    };
    let (currents_ptr, currents_len) = slice_capability(current_pairs)?;
    let (prior_currents_ptr, prior_currents_len) = slice_capability(&context.currents)?;
    let (branch_unknowns_ptr, branch_unknowns_len) =
        slice_capability(&context.branch_current_values)?;
    let (variables_ptr, variables_len) = slice_capability(&context.variables)?;
    let (prelude_slots_ptr, prelude_slots_len) = slice_capability(&context.prelude_slots)?;
    let (evaluation_state_inputs_ptr, evaluation_state_inputs_len) =
        slice_capability(context.evaluation_state_inputs())?;

    Ok(super::WasmJitEvalFrame {
        parameters_ptr,
        parameters_len,
        parameter_given_ptr,
        parameter_given_len,
        port_connected_ptr,
        port_connected_len,
        terminal_voltages_ptr,
        terminal_voltages_len,
        internal_voltages_ptr,
        internal_voltages_len,
        currents_ptr,
        currents_len,
        prior_currents_ptr,
        prior_currents_len,
        branch_unknowns_ptr,
        branch_unknowns_len,
        variables_ptr,
        variables_len,
        prelude_slots_ptr,
        prelude_slots_len,
        evaluation_state_inputs_ptr,
        evaluation_state_inputs_len,
        analysis_mask: context.analysis_query_mask(),
        temperature: context.temperature,
        thermal_voltage_per_kelvin: context.thermal_voltage_per_kelvin,
        time: context.time,
        m_factor: context.multiplicity,
        ..super::WasmJitEvalFrame::default()
    })
}

#[cfg(target_arch = "wasm32")]
fn slice_capability<T>(slice: &[T]) -> Result<(u32, u32), String> {
    let len = u32::try_from(slice.len())
        .map_err(|_| "WASM JIT array length exceeds wasm32".to_owned())?;
    if slice.is_empty() {
        return Ok((0, 0));
    }
    Ok((pointer_offset(slice.as_ptr().cast())?, len))
}

#[cfg(target_arch = "wasm32")]
fn pointer_offset(pointer: *const u8) -> Result<u32, String> {
    u32::try_from(pointer as usize)
        .map_err(|_| "WASM JIT memory capability is outside wasm32".to_owned())
}
