//! The compiled native image and the entry points into it.
//!
//! A [`NativeModel`] owns the [`ExecutableMemory`] holding the emitted code
//! plus the offsets of each entry point within it, and hands out the typed
//! `extern "C"` function pointers the device calls. Because those pointers
//! borrow from memory the model owns, the model must outlive every evaluation
//! — which is why it is held behind an `Arc` alongside the compiled model
//! rather than being reconstructed per instance.
//!
//! It also records the storage each entry requires, so a caller cannot invoke
//! compiled code with an undersized state frame.

use super::runtime::ExecutableMemory;
use super::{EvalContext, JitError, JitResult};
use crate::codegen::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use crate::device::SetupValue;
pub(crate) use crate::jit::current_dependencies::JitCurrentDependencies as NativeCurrentDependencies;
use crate::jit::model_plan::{NativeAssignmentCoverage, NativeNoiseReads, NoiseEntryReads};
use crate::vm::terminal_pair_current_endpoints;

type AssignmentEntry = unsafe extern "C" fn(*const EvalContext, *mut f64);
type ValueEntry = unsafe extern "C" fn(*const EvalContext, *const f64) -> f64;
type StampKernelEntry =
    unsafe extern "C" fn(*const EvalContext, *mut f64, *const NativeStampKernelIo);

/// Caller-owned buffers consumed by the whole-stamp native driver.
///
/// The active mask and Jacobian buffer are validated by the device before
/// entering native code, and the buffer holds zeros: an entry that is always
/// zero is not written. Contribution values are written directly to the
/// `EvalContext::currents` buffer so prior-contribution probes observe them
/// without returning to Rust between expressions.
#[repr(C)]
pub(crate) struct NativeStampKernelIo {
    pub program_active: *const u8,
    pub jacobians: *mut f64,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub(crate) struct CodeOffset(usize);

impl CodeOffset {
    pub(crate) fn new(offset: usize) -> Self {
        Self(offset)
    }

    pub(crate) fn as_usize(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeEntryStarts {
    starts: Vec<CodeOffset>,
}

impl NativeEntryStarts {
    pub(crate) fn new(mut starts: Vec<CodeOffset>) -> Self {
        starts.sort_unstable();
        starts.dedup();
        Self { starts }
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) fn from_entries(entries: &NativeEntryOffsets) -> Self {
        let mut starts = Vec::new();
        starts.extend(entries.assignment);
        starts.extend(entries.prelude);
        starts.extend(entries.post_assignment);
        starts.extend(entries.evaluation_kernel);
        starts.extend(entries.stamp_kernel);
        starts.extend(entries.parameter_defaults.iter().flatten().copied());
        starts.extend(entries.static_conditions.iter().flatten().copied());
        starts.extend(entries.stamp_values.iter().copied());
        starts.extend(entries.limiter_corrections.iter().flatten().copied());
        starts.extend(entries.jacobians.iter().flatten().copied());
        starts.extend(entries.reactive_jacobians.iter().flatten().copied());
        starts.extend(entries.noise_psd.iter().copied());
        starts.extend(entries.noise_exponents.iter().flatten().copied());
        starts.extend(entries.setup.iter());
        Self::new(starts)
    }

    fn contains(&self, offset: CodeOffset) -> bool {
        self.starts.binary_search(&offset).is_ok()
    }

    fn iter(&self) -> impl Iterator<Item = CodeOffset> + '_ {
        self.starts.iter().copied()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeEntryOffsets {
    /// The module's assignment pass, when it has one.
    ///
    /// `None` when the pass has no steps: under the CFG plan a module whose
    /// declared variables are all published by the prelude has nothing left to
    /// assign, and emitting a function whose whole body is a return — then
    /// calling it from both kernels and both drivers on every evaluation — is a
    /// call for no work. Every backend skips it the way it already skips an
    /// absent prelude.
    pub assignment: Option<CodeOffset>,
    /// The CFG route's assignment pass, when the plan carried one.
    ///
    /// Called once per evaluation, between [`Self::assignment`] and the first
    /// value entry. `None` for every postfix plan, and the fused kernels emit
    /// nothing for it then, so a shipped image is byte for byte what it was
    /// before this field existed.
    pub prelude: Option<CodeOffset>,
    pub post_assignment: Option<CodeOffset>,
    pub evaluation_kernel: Option<CodeOffset>,
    pub stamp_kernel: Option<CodeOffset>,
    pub parameter_defaults: Vec<Option<CodeOffset>>,
    pub static_conditions: Vec<Option<CodeOffset>>,
    pub stamp_values: Vec<CodeOffset>,
    pub limiter_corrections: Vec<Option<CodeOffset>>,
    pub jacobians: Vec<Vec<CodeOffset>>,
    pub reactive_jacobians: Vec<Vec<CodeOffset>>,
    pub noise_psd: Vec<CodeOffset>,
    pub noise_exponents: Vec<Option<CodeOffset>>,
    pub setup: NativeSetupEntries,
}

/// The entries configuring an instance, by the plan's own order (see
/// [`NativeSetupPlan`](super::model_plan::NativeSetupPlan)).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeSetupEntries {
    pub constraints: Vec<Vec<CodeOffset>>,
    pub equation_abstols: Vec<Option<CodeOffset>>,
    pub operands: Vec<CodeOffset>,
    pub declarations: Option<CodeOffset>,
    pub initialization: Option<CodeOffset>,
}

impl NativeSetupEntries {
    fn iter(&self) -> impl Iterator<Item = CodeOffset> + '_ {
        self.constraints
            .iter()
            .flatten()
            .chain(self.equation_abstols.iter().flatten())
            .chain(&self.operands)
            .chain(&self.declarations)
            .chain(&self.initialization)
            .copied()
    }
}

/// The entries measuring the module's noise processes, and what each reads.
///
/// Apart from [`NativeEntryOffsets`] because nothing about an evaluation
/// reaches them: they run once per operating point of a noise analysis.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeNoiseEntries {
    /// Why the replay or an injection gain could not be compiled, which is
    /// what a noise analysis of the module reports; there is then no replay
    /// and no gain.
    pub refused: Option<String>,
    /// The noise replay, an assignment pass; `None` when no gain reads a
    /// variable.
    pub replay: Option<CodeOffset>,
    /// Each source's injection gains, in injection order.
    pub gains: Vec<Vec<CodeOffset>>,
    pub metadata: NativeNoiseMetadataEntry,
    pub reads: NativeNoiseReads,
}

/// The grouped-noise metadata entry of an image.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum NativeNoiseMetadataEntry {
    /// The module has no grouped noise process.
    #[default]
    Absent,
    /// A value entry publishing output `i` into variable `num_variables + i`
    /// of the array it is handed, which therefore holds `num_variables +
    /// outputs` values.
    Compiled { entry: CodeOffset, outputs: usize },
    /// Why the metadata could not be compiled: what a noise analysis reports.
    Refused(crate::device::NoiseRefusal),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeRequiredStorage {
    pub state_values: usize,
    pub state_values_prev: usize,
    pub state_initialized: usize,
    pub state_candidate_valid: usize,
    pub state_older_candidate: usize,
    pub lookup_tables: usize,
    pub laplace_filters: usize,
    pub zi_filters: usize,
    pub transition_filters: usize,
    pub slew_filters: usize,
    pub delay_buffers: usize,
    pub cross_detectors: usize,
    /// `f64` slots the plan's CFG prelude publishes into, once per evaluation.
    ///
    /// Sized by the *plan*, not by the module, which is why nothing derives it
    /// here: [`Self::for_model`] reads bytecode, and a prelude exists only in a
    /// plan built through
    /// [`CfgPrelude`](crate::jit::cfg_prelude::CfgPrelude). Zero for every plan
    /// the shipped route builds; each backend's `compile_model_plan` sets it
    /// from `NativeModelPlan::prelude_slot_count`.
    pub prelude_slots: usize,
}

impl NativeRequiredStorage {
    /// The same requirement with room for a prelude's slots.
    ///
    /// Separate from [`Self::for_model`] because the two are read off different
    /// things: everything else is a property of the compiled module, and this
    /// is a property of the plan that module was compiled through.
    pub(crate) fn with_prelude_slots(mut self, slots: usize) -> Self {
        self.prelude_slots = slots;
        self
    }

    /// Refuse a prelude slot array too small for the plan that will write it.
    ///
    /// The analogue of `VerilogADevice::validate_native_variable_storage`, and
    /// it exists for the same reason: generated code addresses the array by a
    /// compile-time index and cannot check it, so the one place that can check
    /// it must, before the first store rather than after it. A larger array is
    /// accepted; the requirement is a floor.
    /// Called by the device before the first evaluation of a plan that has one.
    pub(crate) fn validate_prelude_slot_storage(&self, provided: usize) -> JitResult<()> {
        if provided < self.prelude_slots {
            return Err(JitError::Verifier {
                model: "native".into(),
                detail: format!(
                    "prelude slot storage holds {provided} values but the plan publishes {}",
                    self.prelude_slots
                )
                .into(),
            });
        }
        Ok(())
    }

    pub(crate) fn for_model(model: &CompiledModel) -> Self {
        #[inline]
        fn update_max(max_slot: &mut Option<usize>, index: usize) {
            *max_slot = Some(max_slot.map_or(index, |prev| prev.max(index)));
        }

        #[inline]
        fn required_count(max_slot: Option<usize>) -> usize {
            max_slot.map_or(0, |index| index.saturating_add(1))
        }

        let mut max_state = None;
        let mut max_transition_filter = None;
        let mut max_slew_filter = None;
        let mut max_delay_buffer = None;
        let mut max_cross_detector = None;

        let mut scan_program = |program: &BytecodeProgram| {
            for instruction in &program.instructions {
                match instruction {
                    Instruction::DdtState(index)
                    | Instruction::IdtState(index)
                    | Instruction::IdtModState(index)
                    | Instruction::DdtDerivativeState(index)
                    | Instruction::IdtDerivativeState(index)
                    | Instruction::IdtModDerivativeState(index) => {
                        update_max(&mut max_state, *index)
                    }
                    Instruction::LimitState(index)
                    | Instruction::NamedLimiterPrevious(index)
                    | Instruction::NamedLimiterStore(index) => {
                        update_max(&mut max_state, *index);
                    }
                    Instruction::TransitionState(index)
                    | Instruction::TransitionStateDerivative(index) => {
                        update_max(&mut max_transition_filter, *index);
                    }
                    Instruction::SlewState(index) | Instruction::SlewStateDerivative(index) => {
                        update_max(&mut max_slew_filter, *index)
                    }
                    Instruction::AbsDelayState(index)
                    | Instruction::AbsDelayStateMax(index)
                    | Instruction::AbsDelayStateMixedDerivative(index)
                    | Instruction::AbsDelayStateDerivative(index)
                    | Instruction::AbsDelayStateMixedDerivativeMax(index)
                    | Instruction::AbsDelayStateDerivativeMax(index) => {
                        update_max(&mut max_delay_buffer, *index)
                    }
                    Instruction::CrossState(index)
                    | Instruction::AboveState(index)
                    | Instruction::LastCrossingState(index) => {
                        update_max(&mut max_cross_detector, *index)
                    }
                    _ => {}
                }
            }
        };

        for parameter in &model.parameters {
            if let Some(program) = &parameter.default_program {
                scan_program(program);
            }
        }
        scan_assignment_steps(&model.assignment_steps, &mut scan_program);

        for stamp in &model.stamp_programs {
            if let Some(condition) = &stamp.static_condition {
                scan_program(condition);
            }
            scan_program(&stamp.value_program);
            if let Some(program) = &stamp.limiter_correction {
                scan_program(program);
            }
            for jacobian in &stamp.jacobian_programs {
                scan_program(&jacobian.program);
            }
            for jacobian in &stamp.reactive_jacobians {
                scan_program(&jacobian.program);
            }
        }

        for source in &model.noise_sources {
            scan_program(&source.psd_program);
            if let Some(program) = &source.exponent_program {
                scan_program(program);
            }
        }

        let state_values = required_count(max_state);
        Self {
            state_values,
            state_values_prev: state_values,
            state_initialized: state_values,
            state_candidate_valid: state_values,
            state_older_candidate: state_values,
            lookup_tables: model.lookup_tables.len(),
            laplace_filters: model.laplace_filters.len(),
            zi_filters: model.zi_filters.len(),
            transition_filters: required_count(max_transition_filter),
            slew_filters: required_count(max_slew_filter),
            delay_buffers: required_count(max_delay_buffer),
            cross_detectors: required_count(max_cross_detector),
            prelude_slots: 0,
        }
    }
}

pub(super) fn scan_assignment_steps(
    steps: &[AssignmentStep],
    scan_program: &mut impl FnMut(&BytecodeProgram),
) {
    for step in steps {
        match step {
            AssignmentStep::Initialization { body, .. } => {
                scan_assignment_steps(body, scan_program)
            }
            AssignmentStep::Task(task) => {
                for program in task.expressions() {
                    scan_program(program);
                }
            }
            AssignmentStep::Assign(assignment) => {
                scan_program(&assignment.program);
            }
            AssignmentStep::AssignIndexed { index, value, .. } => {
                scan_program(index);
                scan_program(value);
            }
            AssignmentStep::Loop { condition, body } => {
                scan_program(condition);
                scan_assignment_steps(body, scan_program);
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct PlanStats {
    pub assignment_entry_points: usize,
    pub evaluation_kernel_entry_points: usize,
    pub stamp_kernel_entry_points: usize,
    pub parameter_default_entry_points: usize,
    pub static_condition_entry_points: usize,
    pub stamp_value_entry_points: usize,
    pub limiter_correction_entry_points: usize,
    pub jacobian_entry_points: usize,
    pub reactive_jacobian_entry_points: usize,
    pub noise_source_entry_points: usize,
}

impl PlanStats {
    /// Total number of callable entry points in the executable image.
    pub const fn total_entry_points(self) -> usize {
        self.assignment_entry_points
            + self.evaluation_kernel_entry_points
            + self.stamp_kernel_entry_points
            + self.parameter_default_entry_points
            + self.static_condition_entry_points
            + self.stamp_value_entry_points
            + self.limiter_correction_entry_points
            + self.jacobian_entry_points
            + self.reactive_jacobian_entry_points
            + self.noise_source_entry_points
    }
}

pub struct NativeModel {
    one_step_dae_split_safe: bool,
    periodic_frame_defect: Option<crate::jit::model_plan::PeriodicFrameDefect>,
    evaluated_variables: Option<Vec<usize>>,
    nonzero_jacobians: Option<Vec<Vec<usize>>>,
    pub(crate) jacobian_dependencies: crate::device::linear::JacobianDependencies,
    pub num_terminals: usize,
    pub num_internal_nodes: usize,
    pub num_variables: usize,
    pub num_parameters: usize,
    image: ExecutableMemory,
    entries: NativeEntryOffsets,
    current_dependencies: NativeCurrentDependencies,
    evaluation_kernel_branch_unknowns: Vec<usize>,
    evaluation_kernel_current_order_safe: bool,
    stamp_kernel_branch_unknowns: Vec<usize>,
    stamp_kernel_current_order_safe: bool,
    required_storage: NativeRequiredStorage,
    prelude_only: bool,
    assignment_coverage: NativeAssignmentCoverage,
    noise: NativeNoiseEntries,
    stats: PlanStats,
}

impl std::fmt::Debug for NativeModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeModel")
            .field("num_terminals", &self.num_terminals)
            .field("num_internal_nodes", &self.num_internal_nodes)
            .field("num_variables", &self.num_variables)
            .field("num_parameters", &self.num_parameters)
            .field("image_len", &self.image.len())
            .field("required_storage", &self.required_storage)
            .field("stats", &self.stats)
            .finish()
    }
}

// Safety: NativeModel owns immutable executable memory and immutable entry
// offsets. Calls use only caller-supplied EvalContext/variable pointers.
unsafe impl Send for NativeModel {}
unsafe impl Sync for NativeModel {}

impl NativeModel {
    pub(crate) fn with_one_step_dae_split_safe(mut self, safe: bool) -> Self {
        self.one_step_dae_split_safe = safe;
        self
    }

    pub(crate) fn one_step_dae_split_safe(&self) -> bool {
        self.one_step_dae_split_safe
    }

    pub(crate) fn with_periodic_frame_defect(
        mut self,
        defect: Option<crate::jit::model_plan::PeriodicFrameDefect>,
    ) -> Self {
        self.periodic_frame_defect = defect;
        self
    }

    /// The operator derivative, if any, this code evaluates without the
    /// column a periodic frame needs (see
    /// `NativeModelPlan::untagged_carried_derivative`).
    pub(crate) fn periodic_frame_defect(
        &self,
    ) -> Option<crate::jit::model_plan::PeriodicFrameDefect> {
        self.periodic_frame_defect
    }

    pub(crate) fn with_evaluated_variables(mut self, slots: Vec<usize>) -> Self {
        self.evaluated_variables = Some(slots);
        self
    }

    /// The variables an evaluation by this code may write (see
    /// `NativeModelPlan::evaluated_variables`), where the image names them.
    pub(crate) fn evaluated_variables(&self) -> Option<&[usize]> {
        self.evaluated_variables.as_deref()
    }

    pub(crate) fn with_nonzero_jacobians(mut self, entries: Vec<Vec<usize>>) -> Self {
        self.nonzero_jacobians = Some(entries);
        self
    }

    /// The Jacobian entries this code can find other than zero (see
    /// `NativeModelPlan::nonzero_jacobians`), where the image names them.
    pub(crate) fn nonzero_jacobians(&self) -> Option<&[Vec<usize>]> {
        self.nonzero_jacobians.as_deref()
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) fn from_executable_image(
        num_variables: usize,
        num_parameters: usize,
        image: ExecutableMemory,
        entries: NativeEntryOffsets,
    ) -> JitResult<Self> {
        let current_dependencies = Self::empty_current_dependencies(&entries);
        let entry_starts = NativeEntryStarts::from_entries(&entries);
        Self::from_executable_image_with_dependencies(
            0,
            0,
            num_variables,
            num_parameters,
            0,
            entries.stamp_values.len(),
            image,
            entries,
            entry_starts,
            current_dependencies,
            NativeRequiredStorage::default(),
            NativeAssignmentCoverage::ObservableVariables,
            NativeNoiseEntries::default(),
        )
    }

    pub(crate) fn from_executable_image_with_dependencies(
        num_terminals: usize,
        num_internal_nodes: usize,
        num_variables: usize,
        num_parameters: usize,
        num_branch_unknowns: usize,
        num_contribution_currents: usize,
        image: ExecutableMemory,
        entries: NativeEntryOffsets,
        entry_starts: NativeEntryStarts,
        current_dependencies: NativeCurrentDependencies,
        required_storage: NativeRequiredStorage,
        assignment_coverage: NativeAssignmentCoverage,
        noise: NativeNoiseEntries,
    ) -> JitResult<Self> {
        Self::validate_entry_offsets(&entries, &entry_starts, image.len(), num_parameters)?;
        Self::validate_noise_entries(
            &noise,
            &entry_starts,
            image.len(),
            num_terminals,
            num_branch_unknowns,
            num_contribution_currents,
        )?;
        Self::validate_current_dependencies(
            &entries,
            &current_dependencies,
            num_terminals,
            num_branch_unknowns,
            num_contribution_currents,
        )?;

        let jacobian_entry_points = entries.jacobians.iter().map(Vec::len).sum();
        let reactive_jacobian_entry_points = entries.reactive_jacobians.iter().map(Vec::len).sum();
        let parameter_default_entry_points = entries.parameter_defaults.iter().flatten().count();
        let static_condition_entry_points = entries.static_conditions.iter().flatten().count();
        let noise_source_entry_points =
            entries.noise_psd.len() + entries.noise_exponents.iter().flatten().count();
        let mut evaluation_kernel_branch_unknowns =
            current_dependencies.assignment_branch_unknowns.clone();
        // The prelude runs inside both kernels, so its reads are theirs.
        evaluation_kernel_branch_unknowns
            .extend(current_dependencies.prelude_branch_unknowns.iter().copied());
        evaluation_kernel_branch_unknowns.extend(
            current_dependencies
                .stamp_value_branch_unknowns
                .iter()
                .flatten()
                .copied(),
        );
        evaluation_kernel_branch_unknowns.sort_unstable();
        evaluation_kernel_branch_unknowns.dedup();
        let mut stamp_kernel_branch_unknowns = evaluation_kernel_branch_unknowns.clone();
        stamp_kernel_branch_unknowns.extend(
            current_dependencies
                .jacobian_branch_unknowns
                .iter()
                .flatten()
                .flatten()
                .copied(),
        );
        stamp_kernel_branch_unknowns.sort_unstable();
        stamp_kernel_branch_unknowns.dedup();
        let evaluation_kernel_current_order_safe =
            current_dependencies.evaluation_kernel_order_safe();
        let stamp_kernel_current_order_safe = current_dependencies.stamp_kernel_order_safe();
        let stats = PlanStats {
            assignment_entry_points: usize::from(entries.assignment.is_some())
                + usize::from(entries.post_assignment.is_some()),
            evaluation_kernel_entry_points: usize::from(entries.evaluation_kernel.is_some()),
            stamp_kernel_entry_points: usize::from(entries.stamp_kernel.is_some()),
            parameter_default_entry_points,
            static_condition_entry_points,
            stamp_value_entry_points: entries.stamp_values.len(),
            limiter_correction_entry_points: entries.limiter_corrections.iter().flatten().count(),
            jacobian_entry_points,
            reactive_jacobian_entry_points,
            noise_source_entry_points,
        };

        Ok(Self {
            num_terminals,
            num_internal_nodes,
            num_variables,
            num_parameters,
            image,
            entries,
            current_dependencies,
            evaluation_kernel_branch_unknowns,
            evaluation_kernel_current_order_safe,
            stamp_kernel_branch_unknowns,
            stamp_kernel_current_order_safe,
            one_step_dae_split_safe: false,
            periodic_frame_defect: None,
            evaluated_variables: None,
            nonzero_jacobians: None,
            jacobian_dependencies: Default::default(),
            // Every image, including a reloaded image, is constructed here.
            // Freeze the requirements, never an instance's mutable buffer lengths.
            prelude_only: required_storage.with_prelude_slots(0)
                == NativeRequiredStorage::default(),
            required_storage,
            assignment_coverage,
            noise,
            stats,
        })
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) fn new_for_test(
        num_variables: usize,
        stamp_value_entry_points: usize,
        jacobian_entry_points: Vec<usize>,
        reactive_jacobian_entry_points: Vec<usize>,
    ) -> Self {
        Self::new_for_test_with_shape(
            0,
            0,
            num_variables,
            stamp_value_entry_points,
            jacobian_entry_points,
            reactive_jacobian_entry_points,
        )
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) fn new_for_test_with_shape(
        num_terminals: usize,
        num_internal_nodes: usize,
        num_variables: usize,
        stamp_value_entry_points: usize,
        jacobian_entry_points: Vec<usize>,
        reactive_jacobian_entry_points: Vec<usize>,
    ) -> Self {
        let mut bytes = vec![0xC3]; // assignment: ret
        let stamp_entry = append_test_value_stub(&mut bytes, 1);
        let jacobian_entry = append_test_value_stub(&mut bytes, 2);
        let reactive_jacobian_entry = append_test_value_stub(&mut bytes, 3);
        let image = ExecutableMemory::allocate(&bytes).expect("allocate native test image");
        assert_eq!(
            jacobian_entry_points.len(),
            stamp_value_entry_points,
            "test native model must provide one Jacobian row per stamp"
        );
        assert_eq!(
            reactive_jacobian_entry_points.len(),
            stamp_value_entry_points,
            "test native model must provide one reactive-Jacobian row per stamp"
        );
        let entries = NativeEntryOffsets {
            assignment: Some(CodeOffset::new(0)),
            prelude: None,
            post_assignment: None,
            evaluation_kernel: None,
            stamp_kernel: None,
            parameter_defaults: vec![],
            static_conditions: vec![Some(stamp_entry); stamp_value_entry_points],
            stamp_values: vec![stamp_entry; stamp_value_entry_points],
            limiter_corrections: vec![None; stamp_value_entry_points],
            jacobians: jacobian_entry_points
                .into_iter()
                .map(|count| vec![jacobian_entry; count])
                .collect(),
            reactive_jacobians: reactive_jacobian_entry_points
                .into_iter()
                .map(|count| vec![reactive_jacobian_entry; count])
                .collect(),
            noise_psd: vec![],
            noise_exponents: vec![],
            setup: Default::default(),
        };

        let entry_starts = NativeEntryStarts::from_entries(&entries);
        let current_dependencies = Self::empty_current_dependencies(&entries);
        Self::from_executable_image_with_dependencies(
            num_terminals,
            num_internal_nodes,
            num_variables,
            0,
            0,
            entries.stamp_values.len(),
            image,
            entries,
            entry_starts,
            current_dependencies,
            NativeRequiredStorage::default(),
            NativeAssignmentCoverage::ObservableVariables,
            NativeNoiseEntries::default(),
        )
        .expect("publish native test model")
    }

    fn validate_entry_offsets(
        entries: &NativeEntryOffsets,
        entry_starts: &NativeEntryStarts,
        image_len: usize,
        num_parameters: usize,
    ) -> JitResult<()> {
        if entries.parameter_defaults.len() != num_parameters {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: format!(
                    "parameter-default entry shape {} does not match parameter count {}",
                    entries.parameter_defaults.len(),
                    num_parameters
                )
                .into(),
            });
        }
        if entries.static_conditions.len() != entries.stamp_values.len() {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "static-condition entry shape does not match stamp entry shape".into(),
            });
        }
        if entries.jacobians.len() != entries.stamp_values.len() {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "jacobian entry shape does not match stamp entry shape".into(),
            });
        }
        if entries.limiter_corrections.len() != entries.stamp_values.len() {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "limiter-correction entry shape does not match stamp entry shape".into(),
            });
        }
        if entries.reactive_jacobians.len() != entries.stamp_values.len() {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "reactive-jacobian entry shape does not match stamp entry shape".into(),
            });
        }
        if entries.noise_exponents.len() != entries.noise_psd.len() {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "noise exponent entry shape does not match noise PSD entry shape".into(),
            });
        }

        for offset in entry_starts.iter() {
            Self::validate_entry_start(offset, image_len)?;
        }

        for offset in entries.setup.iter() {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        if let Some(offset) = entries.assignment {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        if let Some(offset) = entries.prelude {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        if let Some(offset) = entries.post_assignment {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        if let Some(offset) = entries.evaluation_kernel {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        if let Some(offset) = entries.stamp_kernel {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        for offset in entries.parameter_defaults.iter().flatten() {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        for offset in entries.static_conditions.iter().flatten() {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        for offset in &entries.stamp_values {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        for offset in entries.limiter_corrections.iter().flatten() {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        for stamp_entries in &entries.jacobians {
            for offset in stamp_entries {
                Self::validate_entry_offset(*offset, entry_starts, image_len)?;
            }
        }
        for stamp_entries in &entries.reactive_jacobians {
            for offset in stamp_entries {
                Self::validate_entry_offset(*offset, entry_starts, image_len)?;
            }
        }
        for offset in &entries.noise_psd {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        for offset in entries.noise_exponents.iter().flatten() {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        Ok(())
    }

    /// Refuse noise entries outside the image or reading outside the module,
    /// as [`Self::validate_entry_offsets`] and
    /// [`Self::validate_current_dependencies`] refuse the evaluation's.
    fn validate_noise_entries(
        noise: &NativeNoiseEntries,
        entry_starts: &NativeEntryStarts,
        image_len: usize,
        num_terminals: usize,
        num_branch_unknowns: usize,
        num_contribution_currents: usize,
    ) -> JitResult<()> {
        if noise.refused.is_some() && (noise.replay.is_some() || !noise.gains.is_empty()) {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "a refused noise measurement still carries entries".into(),
            });
        }
        if let Some(offset) = noise.replay {
            Self::validate_entry_offset(offset, entry_starts, image_len)?;
        }
        for offset in noise.gains.iter().flatten() {
            Self::validate_entry_offset(*offset, entry_starts, image_len)?;
        }
        if let NativeNoiseMetadataEntry::Compiled { entry, .. } = &noise.metadata {
            Self::validate_entry_offset(*entry, entry_starts, image_len)?;
        }
        if noise.reads.gains.len() != noise.gains.len()
            || noise
                .reads
                .gains
                .iter()
                .zip(&noise.gains)
                .any(|(reads, entries)| reads.len() != entries.len())
        {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "noise gain dependency shape does not match its entries".into(),
            });
        }
        let validate = |name: &str, reads: &NoiseEntryReads| -> JitResult<()> {
            Self::validate_current_pair_dependency_list(name, &reads.current_pairs, num_terminals)?;
            Self::validate_prior_current_dependency_list(
                name,
                &reads.prior_currents,
                num_contribution_currents,
            )?;
            Self::validate_branch_unknown_dependency_list(
                name,
                &reads.branch_unknowns,
                num_branch_unknowns,
            )
        };
        validate("noise replay", &noise.reads.replay)?;
        validate("noise metadata", &noise.reads.metadata)?;
        for (source, row) in noise.reads.gains.iter().enumerate() {
            for (injection, reads) in row.iter().enumerate() {
                validate(&format!("noise gain {source}.{injection}"), reads)?;
            }
        }
        Ok(())
    }

    fn validate_entry_start(offset: CodeOffset, image_len: usize) -> JitResult<()> {
        if offset.0 >= image_len {
            return Err(JitError::ExecutableMemory {
                detail: format!(
                    "entry offset {} outside executable image length {}",
                    offset.0, image_len
                )
                .into(),
            });
        }
        Ok(())
    }

    fn validate_entry_offset(
        offset: CodeOffset,
        entry_starts: &NativeEntryStarts,
        image_len: usize,
    ) -> JitResult<()> {
        Self::validate_entry_start(offset, image_len)?;
        if !entry_starts.contains(offset) {
            return Err(JitError::ExecutableMemory {
                detail: format!(
                    "entry offset {} was not recorded as a native function start; no interpreter fallback",
                    offset.0
                )
                .into(),
            });
        }
        Ok(())
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    fn empty_current_dependencies(entries: &NativeEntryOffsets) -> NativeCurrentDependencies {
        NativeCurrentDependencies {
            prelude_branch_unknowns: Vec::new(),
            assignment_current_pairs: Vec::new(),
            assignment_prior_currents: Vec::new(),
            assignment_branch_unknowns: Vec::new(),
            post_assignment_current_pairs: Vec::new(),
            post_assignment_prior_currents: Vec::new(),
            post_assignment_branch_unknowns: Vec::new(),
            static_condition_branch_unknowns: vec![Vec::new(); entries.static_conditions.len()],
            stamp_values: vec![Vec::new(); entries.stamp_values.len()],
            stamp_value_prior_currents: vec![Vec::new(); entries.stamp_values.len()],
            stamp_value_branch_unknowns: vec![Vec::new(); entries.stamp_values.len()],
            jacobians: entries
                .jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            jacobian_prior_currents: entries
                .jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            jacobian_branch_unknowns: entries
                .jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            reactive_jacobians: entries
                .reactive_jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            reactive_jacobian_prior_currents: entries
                .reactive_jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            reactive_jacobian_branch_unknowns: entries
                .reactive_jacobians
                .iter()
                .map(|entries| vec![Vec::new(); entries.len()])
                .collect(),
            noise_psd: vec![Vec::new(); entries.noise_psd.len()],
            noise_psd_prior_currents: vec![Vec::new(); entries.noise_psd.len()],
            noise_psd_branch_unknowns: vec![Vec::new(); entries.noise_psd.len()],
            noise_exponents: vec![Vec::new(); entries.noise_exponents.len()],
            noise_exponent_prior_currents: vec![Vec::new(); entries.noise_exponents.len()],
            noise_exponent_branch_unknowns: vec![Vec::new(); entries.noise_exponents.len()],
        }
    }

    fn validate_current_dependencies(
        entries: &NativeEntryOffsets,
        dependencies: &NativeCurrentDependencies,
        num_terminals: usize,
        num_branch_unknowns: usize,
        num_contribution_currents: usize,
    ) -> JitResult<()> {
        if dependencies.static_condition_branch_unknowns.len() != entries.static_conditions.len()
            || dependencies.stamp_values.len() != entries.stamp_values.len()
            || dependencies.stamp_value_prior_currents.len() != entries.stamp_values.len()
            || dependencies.stamp_value_branch_unknowns.len() != entries.stamp_values.len()
            || dependencies.jacobians.len() != entries.jacobians.len()
            || dependencies.jacobian_prior_currents.len() != entries.jacobians.len()
            || dependencies.jacobian_branch_unknowns.len() != entries.jacobians.len()
            || dependencies.reactive_jacobians.len() != entries.reactive_jacobians.len()
            || dependencies.reactive_jacobian_prior_currents.len()
                != entries.reactive_jacobians.len()
            || dependencies.reactive_jacobian_branch_unknowns.len()
                != entries.reactive_jacobians.len()
            || dependencies
                .jacobians
                .iter()
                .zip(&entries.jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies
                .jacobian_prior_currents
                .iter()
                .zip(&entries.jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies
                .jacobian_branch_unknowns
                .iter()
                .zip(&entries.jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies
                .reactive_jacobians
                .iter()
                .zip(&entries.reactive_jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies
                .reactive_jacobian_prior_currents
                .iter()
                .zip(&entries.reactive_jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies
                .reactive_jacobian_branch_unknowns
                .iter()
                .zip(&entries.reactive_jacobians)
                .any(|(dependencies, entries)| dependencies.len() != entries.len())
            || dependencies.noise_psd.len() != entries.noise_psd.len()
            || dependencies.noise_psd_prior_currents.len() != entries.noise_psd.len()
            || dependencies.noise_psd_branch_unknowns.len() != entries.noise_psd.len()
            || dependencies.noise_exponents.len() != entries.noise_exponents.len()
            || dependencies.noise_exponent_prior_currents.len() != entries.noise_exponents.len()
            || dependencies.noise_exponent_branch_unknowns.len() != entries.noise_exponents.len()
        {
            return Err(JitError::InternalCompilerError {
                model: "native-model".into(),
                detail: "current dependency shape does not match native entry shape".into(),
            });
        }

        Self::validate_current_pair_dependency_list(
            "assignment",
            &dependencies.assignment_current_pairs,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_list(
            "post-assignment",
            &dependencies.post_assignment_current_pairs,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_table(
            "stamp value",
            &dependencies.stamp_values,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_nested_table(
            "jacobian",
            &dependencies.jacobians,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_nested_table(
            "reactive jacobian",
            &dependencies.reactive_jacobians,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_table(
            "noise psd",
            &dependencies.noise_psd,
            num_terminals,
        )?;
        Self::validate_current_pair_dependency_table(
            "noise exponent",
            &dependencies.noise_exponents,
            num_terminals,
        )?;

        // The assignment passes probe the *model's* contributions, which is not
        // the same number as this image's stamp entries: an observation image
        // carries the pass and no entry at all.
        Self::validate_prior_current_dependency_list(
            "assignment",
            &dependencies.assignment_prior_currents,
            num_contribution_currents,
        )?;
        Self::validate_prior_current_dependency_list(
            "post-assignment",
            &dependencies.post_assignment_prior_currents,
            num_contribution_currents,
        )?;
        Self::validate_prior_current_dependency_table(
            "stamp value",
            &dependencies.stamp_value_prior_currents,
            entries.stamp_values.len(),
        )?;
        Self::validate_prior_current_dependency_nested_table(
            "jacobian",
            &dependencies.jacobian_prior_currents,
            entries.stamp_values.len(),
        )?;
        Self::validate_prior_current_dependency_nested_table(
            "reactive jacobian",
            &dependencies.reactive_jacobian_prior_currents,
            entries.stamp_values.len(),
        )?;
        Self::validate_prior_current_dependency_table(
            "noise psd",
            &dependencies.noise_psd_prior_currents,
            entries.stamp_values.len(),
        )?;
        Self::validate_prior_current_dependency_table(
            "noise exponent",
            &dependencies.noise_exponent_prior_currents,
            entries.stamp_values.len(),
        )?;

        Self::validate_branch_unknown_dependency_list(
            "assignment",
            &dependencies.assignment_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_list(
            "post-assignment",
            &dependencies.post_assignment_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_table(
            "static condition",
            &dependencies.static_condition_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_table(
            "stamp value",
            &dependencies.stamp_value_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_nested_table(
            "jacobian",
            &dependencies.jacobian_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_nested_table(
            "reactive jacobian",
            &dependencies.reactive_jacobian_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_table(
            "noise psd",
            &dependencies.noise_psd_branch_unknowns,
            num_branch_unknowns,
        )?;
        Self::validate_branch_unknown_dependency_table(
            "noise exponent",
            &dependencies.noise_exponent_branch_unknowns,
            num_branch_unknowns,
        )?;

        Ok(())
    }

    fn validate_prior_current_dependency_table(
        table_name: &str,
        dependencies: &[Vec<usize>],
        contribution_current_count: usize,
    ) -> JitResult<()> {
        for (entry_index, entry_dependencies) in dependencies.iter().enumerate() {
            Self::validate_prior_current_dependency_list(
                &format!("{table_name} {entry_index}"),
                entry_dependencies,
                contribution_current_count,
            )?;
        }
        Ok(())
    }

    fn validate_prior_current_dependency_nested_table(
        table_name: &str,
        dependencies: &[Vec<Vec<usize>>],
        contribution_current_count: usize,
    ) -> JitResult<()> {
        for (outer_index, outer_dependencies) in dependencies.iter().enumerate() {
            for (inner_index, entry_dependencies) in outer_dependencies.iter().enumerate() {
                Self::validate_prior_current_dependency_list(
                    &format!("{table_name} {outer_index}.{inner_index}"),
                    entry_dependencies,
                    contribution_current_count,
                )?;
            }
        }
        Ok(())
    }

    fn validate_prior_current_dependency_list(
        dependency_name: &str,
        dependencies: &[usize],
        contribution_current_count: usize,
    ) -> JitResult<()> {
        for index in dependencies {
            if *index >= contribution_current_count {
                return Err(JitError::InternalCompilerError {
                    model: "native-model".into(),
                    detail: format!(
                        "{dependency_name} prior contribution current dependency {index} outside compiled contribution current count {contribution_current_count}"
                    )
                    .into(),
                });
            }
        }
        Ok(())
    }

    fn validate_current_pair_dependency_table(
        table_name: &str,
        dependencies: &[Vec<usize>],
        num_terminals: usize,
    ) -> JitResult<()> {
        for (entry_index, entry_dependencies) in dependencies.iter().enumerate() {
            Self::validate_current_pair_dependency_list(
                &format!("{table_name} {entry_index}"),
                entry_dependencies,
                num_terminals,
            )?;
        }
        Ok(())
    }

    fn validate_current_pair_dependency_nested_table(
        table_name: &str,
        dependencies: &[Vec<Vec<usize>>],
        num_terminals: usize,
    ) -> JitResult<()> {
        for (outer_index, outer_dependencies) in dependencies.iter().enumerate() {
            for (inner_index, entry_dependencies) in outer_dependencies.iter().enumerate() {
                Self::validate_current_pair_dependency_list(
                    &format!("{table_name} {outer_index}.{inner_index}"),
                    entry_dependencies,
                    num_terminals,
                )?;
            }
        }
        Ok(())
    }

    fn validate_current_pair_dependency_list(
        dependency_name: &str,
        dependencies: &[usize],
        num_terminals: usize,
    ) -> JitResult<()> {
        for index in dependencies {
            if terminal_pair_current_endpoints(*index, num_terminals).is_none() {
                return Err(JitError::InternalCompilerError {
                    model: "native-model".into(),
                    detail: format!(
                        "{dependency_name} terminal-pair current dependency {index} invalid for compiled terminal count {num_terminals}"
                    )
                    .into(),
                });
            }
        }
        Ok(())
    }

    fn validate_branch_unknown_dependency_table(
        table_name: &str,
        dependencies: &[Vec<usize>],
        num_branch_unknowns: usize,
    ) -> JitResult<()> {
        for (entry_index, entry_dependencies) in dependencies.iter().enumerate() {
            Self::validate_branch_unknown_dependency_list(
                &format!("{table_name} {entry_index}"),
                entry_dependencies,
                num_branch_unknowns,
            )?;
        }
        Ok(())
    }

    fn validate_branch_unknown_dependency_nested_table(
        table_name: &str,
        dependencies: &[Vec<Vec<usize>>],
        num_branch_unknowns: usize,
    ) -> JitResult<()> {
        for (outer_index, outer_dependencies) in dependencies.iter().enumerate() {
            for (inner_index, entry_dependencies) in outer_dependencies.iter().enumerate() {
                Self::validate_branch_unknown_dependency_list(
                    &format!("{table_name} {outer_index}.{inner_index}"),
                    entry_dependencies,
                    num_branch_unknowns,
                )?;
            }
        }
        Ok(())
    }

    fn validate_branch_unknown_dependency_list(
        dependency_name: &str,
        dependencies: &[usize],
        num_branch_unknowns: usize,
    ) -> JitResult<()> {
        for index in dependencies {
            if *index >= num_branch_unknowns {
                return Err(JitError::InternalCompilerError {
                    model: "native-model".into(),
                    detail: format!(
                        "{dependency_name} branch-current unknown dependency {index} outside compiled branch-current unknown count {num_branch_unknowns}"
                    )
                    .into(),
                });
            }
        }
        Ok(())
    }

    fn entry_ptr(&self, offset: CodeOffset) -> *const u8 {
        self.image
            .ptr_at(offset.0)
            .expect("validated native entry offset")
    }

    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(crate) fn stamp_kernel_address_for_test(&self) -> *const u8 {
        self.entry_ptr(
            self.entries
                .stamp_kernel
                .expect("compiled native model has a stamp kernel"),
        )
    }

    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(crate) fn stamp_value_address_for_test(&self, index: usize) -> *const u8 {
        self.entry_ptr(self.entries.stamp_values[index])
    }

    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(crate) fn prelude_address_for_test(&self) -> *const u8 {
        self.entry_ptr(
            self.entries
                .prelude
                .expect("compiled native model has a prelude"),
        )
    }

    /// Whether an evaluation of this image leaves every named variable
    /// published, so a readback needs no observation pass.
    pub(crate) fn publishes_observable_variables(&self) -> bool {
        self.assignment_coverage == NativeAssignmentCoverage::ObservableVariables
    }

    /// Runs the module's assignment pass. Returns `false` when the plan had no
    /// steps for one, in which case there is no function to call.
    pub(crate) fn run_assignments(&self, ctx: &EvalContext, vars: *mut f64) -> bool {
        let Some(offset) = self.entries.assignment else {
            return false;
        };
        // Safety: from_executable_image validated this offset is inside the
        // executable image owned by self, and the backend records it with the
        // AssignmentEntry ABI.
        let entry: AssignmentEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: callers provide pointers matching the native assignment ABI.
        unsafe { entry(ctx as *const EvalContext, vars) };
        true
    }

    /// Runs one cold pre-simulation phase's steps, which a phase without any
    /// has no function for.
    pub(crate) fn run_initialization(
        &self,
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
        ctx: &EvalContext,
        vars: *mut f64,
    ) {
        use rspice_veriloga_runtime::AnalogEvaluationPhase;
        let offset = match phase {
            AnalogEvaluationPhase::Declarations => self.entries.setup.declarations,
            _ => self.entries.setup.initialization,
        };
        let Some(offset) = offset else {
            return;
        };
        // Safety: construction validated that `offset` is a recorded function
        // start emitted with the AssignmentEntry ABI.
        let entry: AssignmentEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: callers provide pointers matching the native assignment ABI.
        unsafe { entry(ctx as *const EvalContext, vars) };
    }

    /// The value of one setup program, `None` where the plan has none there.
    pub(crate) fn run_setup_value(
        &self,
        value: SetupValue,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        let setup = &self.entries.setup;
        let offset = match value {
            SetupValue::Constraint { parameter, program } => {
                *setup.constraints.get(parameter)?.get(program)?
            }
            SetupValue::EquationAbstol(source) => (*setup.equation_abstols.get(source)?)?,
            SetupValue::Operand(operand) => *setup.operands.get(operand)?,
        };
        Some(self.run_value_entry(offset, ctx, vars))
    }

    /// Whether this image carries the post-current half of the assignment pass.
    pub(crate) fn has_post_assignment_pass(&self) -> bool {
        self.entries.post_assignment.is_some()
    }

    /// Runs the CFG route's assignment pass, which publishes every value entry's
    /// output into a prelude slot. Returns `false` when the plan had none.
    ///
    /// Ordered between [`Self::run_assignments`] and the first value entry, and
    /// nowhere else: it reads the variables the assignment pass wrote, and its
    /// slots are what every value entry of a prelude-bearing plan returns.
    pub(crate) fn run_prelude(&self, ctx: &EvalContext, vars: *const f64) -> bool {
        let Some(offset) = self.entries.prelude else {
            return false;
        };
        self.debug_assert_prelude_storage(ctx);
        // The value ABI: the prelude publishes through the context's slot array
        // and returns a constant nothing reads.
        self.run_value_entry(offset, ctx, vars);
        true
    }

    /// Branch unknowns the prelude reads, which the runtime validates before
    /// running it rather than before each entry it publishes for.
    pub(crate) fn prelude_branch_unknowns(&self) -> &[usize] {
        &self.current_dependencies.prelude_branch_unknowns
    }

    /// Runs assignments whose values depend on the completed contribution-current
    /// vector. Returns `false` when the model has no such assignments.
    pub(crate) fn run_post_assignments(&self, ctx: &EvalContext, vars: *mut f64) -> bool {
        let Some(offset) = self.entries.post_assignment else {
            return false;
        };
        // Safety: construction validated that `offset` is a recorded function
        // start emitted with the AssignmentEntry ABI.
        let entry: AssignmentEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: callers provide pointers matching the native assignment ABI.
        unsafe { entry(ctx as *const EvalContext, vars) };
        true
    }

    /// Refuse, in the build where refusing is possible, a context too small for
    /// the prelude this plan publishes into.
    ///
    /// Generated code addresses a prelude slot by a compile-time index and
    /// cannot check it, so a context sized for a plan without a prelude is a
    /// store through a null pointer — a segmentation fault with no name on it.
    /// `crate::device` catches that before the first evaluation through
    /// [`NativeRequiredStorage::validate_prelude_slot_storage`]; this catches a
    /// caller that never went through the device, which since the flip means any
    /// test that hands a production-compiled plan a hand-built [`EvalContext`].
    ///
    /// A `debug_assert` rather than a check: the release path is the device's,
    /// which already validated, and this must not put a branch on the entry to
    /// every evaluation.
    #[track_caller]
    fn debug_assert_prelude_storage(&self, ctx: &EvalContext) {
        debug_assert!(
            self.required_storage.prelude_slots == 0
                || ctx.prelude_slots_len >= self.required_storage.prelude_slots,
            "the context provides {} prelude slots and this plan publishes {}",
            ctx.prelude_slots_len,
            self.required_storage.prelude_slots
        );
    }

    /// Runs the fused assignment/value/Jacobian driver when this image has one.
    pub(crate) fn run_stamp_kernel(
        &self,
        ctx: &EvalContext,
        vars: *mut f64,
        io: &NativeStampKernelIo,
    ) -> bool {
        let Some(offset) = self.entries.stamp_kernel else {
            return false;
        };
        self.debug_assert_prelude_storage(ctx);
        // Safety: construction validated that `offset` is a recorded function
        // start in the executable image, emitted with StampKernelEntry's ABI.
        let entry: StampKernelEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: the device validates and pins every pointee for the call.
        unsafe { entry(ctx as *const EvalContext, vars, io) };
        true
    }

    /// Runs the fused assignment/value-only driver when this image has one.
    pub(crate) fn run_evaluation_kernel(
        &self,
        ctx: &EvalContext,
        vars: *mut f64,
        io: &NativeStampKernelIo,
    ) -> bool {
        let Some(offset) = self.entries.evaluation_kernel else {
            return false;
        };
        self.debug_assert_prelude_storage(ctx);
        // Safety: construction validated that `offset` is a recorded function
        // start emitted with StampKernelEntry's ABI. The evaluation driver does
        // not dereference the Jacobian pointer in `io`.
        let entry: StampKernelEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: the device validates and pins every pointee for the call.
        unsafe { entry(ctx as *const EvalContext, vars, io) };
        true
    }

    pub(crate) fn assignment_current_pairs(&self) -> &[usize] {
        &self.current_dependencies.assignment_current_pairs
    }

    pub(crate) fn assignment_prior_currents(&self) -> &[usize] {
        &self.current_dependencies.assignment_prior_currents
    }

    pub(crate) fn assignment_branch_unknowns(&self) -> &[usize] {
        &self.current_dependencies.assignment_branch_unknowns
    }

    pub(crate) fn post_assignment_current_pairs(&self) -> &[usize] {
        &self.current_dependencies.post_assignment_current_pairs
    }

    pub(crate) fn post_assignment_prior_currents(&self) -> &[usize] {
        &self.current_dependencies.post_assignment_prior_currents
    }

    pub(crate) fn post_assignment_branch_unknowns(&self) -> &[usize] {
        &self.current_dependencies.post_assignment_branch_unknowns
    }

    /// Whether the fused evaluation driver preserves contribution-current
    /// ordering semantics for every assignment and value expression.
    pub(crate) fn evaluation_kernel_is_eligible(&self) -> bool {
        self.entries.evaluation_kernel.is_some() && self.evaluation_kernel_current_order_safe
    }

    pub(crate) fn evaluation_kernel_branch_unknowns(&self) -> &[usize] {
        &self.evaluation_kernel_branch_unknowns
    }

    /// Whether the fused stamp driver preserves contribution-current ordering
    /// semantics for assignment, value, and Jacobian expressions.
    pub(crate) fn stamp_kernel_is_eligible(&self) -> bool {
        self.entries.stamp_kernel.is_some()
            && self.stamp_kernel_current_order_safe
            && self.stats.limiter_correction_entry_points == 0
    }

    pub(crate) fn stamp_kernel_branch_unknowns(&self) -> &[usize] {
        &self.stamp_kernel_branch_unknowns
    }

    pub(crate) fn run_parameter_default(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .parameter_defaults
            .get(index)
            .and_then(|offset| offset.map(|offset| self.run_value_entry(offset, ctx, vars)))
    }

    pub(crate) fn run_stamp_value(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .stamp_values
            .get(index)
            .copied()
            .map(|offset| self.run_value_entry(offset, ctx, vars))
    }

    pub(crate) fn run_static_condition(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .static_conditions
            .get(index)
            .and_then(|offset| offset.map(|offset| self.run_value_entry(offset, ctx, vars)))
    }

    pub(crate) fn run_limiter_correction(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .limiter_corrections
            .get(index)
            .and_then(|offset| offset.map(|offset| self.run_value_entry(offset, ctx, vars)))
    }

    pub(crate) fn stamp_value_current_pairs(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .stamp_values
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn stamp_value_prior_currents(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .stamp_value_prior_currents
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn static_condition_branch_unknowns(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .static_condition_branch_unknowns
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn stamp_value_branch_unknowns(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .stamp_value_branch_unknowns
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn run_jacobian(
        &self,
        stamp: usize,
        entry: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .jacobians
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .copied()
            .map(|offset| self.run_value_entry(offset, ctx, vars))
    }

    pub(crate) fn jacobian_current_pairs(&self, stamp: usize, entry: usize) -> Option<&[usize]> {
        self.current_dependencies
            .jacobians
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn jacobian_prior_currents(&self, stamp: usize, entry: usize) -> Option<&[usize]> {
        self.current_dependencies
            .jacobian_prior_currents
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn jacobian_branch_unknowns(&self, stamp: usize, entry: usize) -> Option<&[usize]> {
        self.current_dependencies
            .jacobian_branch_unknowns
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn run_reactive_jacobian(
        &self,
        stamp: usize,
        entry: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .reactive_jacobians
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .copied()
            .map(|offset| self.run_value_entry(offset, ctx, vars))
    }

    pub(crate) fn reactive_jacobian_current_pairs(
        &self,
        stamp: usize,
        entry: usize,
    ) -> Option<&[usize]> {
        self.current_dependencies
            .reactive_jacobians
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn reactive_jacobian_prior_currents(
        &self,
        stamp: usize,
        entry: usize,
    ) -> Option<&[usize]> {
        self.current_dependencies
            .reactive_jacobian_prior_currents
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn reactive_jacobian_branch_unknowns(
        &self,
        stamp: usize,
        entry: usize,
    ) -> Option<&[usize]> {
        self.current_dependencies
            .reactive_jacobian_branch_unknowns
            .get(stamp)
            .and_then(|entries| entries.get(entry))
            .map(Vec::as_slice)
    }

    pub(crate) fn run_noise_psd(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .noise_psd
            .get(index)
            .copied()
            .map(|offset| self.run_value_entry(offset, ctx, vars))
    }

    pub(crate) fn noise_psd_current_pairs(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_psd
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn noise_psd_prior_currents(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_psd_prior_currents
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn noise_psd_branch_unknowns(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_psd_branch_unknowns
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn run_noise_exponent(
        &self,
        index: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.entries
            .noise_exponents
            .get(index)
            .and_then(|offset| offset.map(|offset| self.run_value_entry(offset, ctx, vars)))
    }

    pub(crate) fn noise_exponent_current_pairs(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_exponents
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn noise_exponent_prior_currents(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_exponent_prior_currents
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn noise_exponent_branch_unknowns(&self, index: usize) -> Option<&[usize]> {
        self.current_dependencies
            .noise_exponent_branch_unknowns
            .get(index)
            .map(Vec::as_slice)
    }

    pub(crate) fn only_requires_prelude_storage(&self) -> bool {
        self.prelude_only
    }

    pub(crate) fn required_storage(&self) -> NativeRequiredStorage {
        self.required_storage
    }

    /// The image's noise entries, and what each reads.
    pub(crate) fn noise_entries(&self) -> &NativeNoiseEntries {
        &self.noise
    }

    /// Runs the noise replay into `vars`; a no-op when the image has none,
    /// which is when no gain reads a variable.
    pub(crate) fn run_noise_replay(&self, ctx: &EvalContext, vars: *mut f64) {
        let Some(offset) = self.noise.replay else {
            return;
        };
        // Safety: construction validated that `offset` is a recorded function
        // start emitted with the AssignmentEntry ABI.
        let entry: AssignmentEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: callers provide pointers matching the native assignment ABI.
        unsafe { entry(ctx as *const EvalContext, vars) };
    }

    /// One injection's gain, or `None` when the image has no such entry.
    pub(crate) fn run_noise_gain(
        &self,
        source: usize,
        injection: usize,
        ctx: &EvalContext,
        vars: *const f64,
    ) -> Option<f64> {
        self.noise
            .gains
            .get(source)?
            .get(injection)
            .copied()
            .map(|offset| self.run_value_entry(offset, ctx, vars))
    }

    /// Runs the grouped-noise metadata into `vars`, which the caller sized to
    /// `num_variables` plus the entry's outputs; a no-op when the image has no
    /// compiled metadata, which the caller has already refused.
    pub(crate) fn run_noise_metadata(&self, ctx: &EvalContext, vars: &mut [f64]) {
        let NativeNoiseMetadataEntry::Compiled { entry, outputs } = self.noise.metadata else {
            return;
        };
        assert!(
            vars.len() >= self.num_variables + outputs,
            "noise metadata publishes {outputs} values past {} variables into {}",
            self.num_variables,
            vars.len()
        );
        // The value ABI: the entry publishes through the variable array and
        // returns a constant nothing reads.
        self.run_value_entry(entry, ctx, vars.as_mut_ptr());
    }

    fn run_value_entry(&self, offset: CodeOffset, ctx: &EvalContext, vars: *const f64) -> f64 {
        // Safety: from_executable_image validated this offset is inside the
        // executable image owned by self, and the backend records it with the
        // ValueEntry ABI.
        let entry: ValueEntry = unsafe { std::mem::transmute(self.entry_ptr(offset)) };
        // Safety: callers provide pointers matching the native value-entry ABI.
        unsafe { entry(ctx as *const EvalContext, vars) }
    }

    pub fn chunk_count(&self) -> usize {
        self.stats.assignment_entry_points
    }

    pub fn native_stamp_count(&self) -> usize {
        self.stats.stamp_value_entry_points
    }

    /// Size of the immutable executable image, including entry alignment and literals.
    pub fn code_size_bytes(&self) -> usize {
        self.image.len()
    }

    /// The published image, for digesting a compiled model's machine code.
    ///
    /// Gated like `code_identity`, the census that reads it, because it is the
    /// only caller, and an AArch64 or Windows test build compiles it out and
    /// then denies this as dead code.
    #[cfg(all(
        test,
        feature = "native",
        feature = "rust-codegen",
        target_arch = "x86_64",
        not(windows)
    ))]
    pub(crate) fn image_bytes(&self) -> &[u8] {
        self.image.as_bytes()
    }

    pub fn plan_stats(&self) -> PlanStats {
        self.stats
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
fn append_test_value_stub(bytes: &mut Vec<u8>, value: u32) -> CodeOffset {
    let offset = CodeOffset::new(bytes.len());
    // mov eax, imm32; cvtsi2sd xmm0, eax; ret
    bytes.push(0xB8);
    bytes.extend_from_slice(&value.to_le_bytes());
    bytes.extend_from_slice(&[0xF2, 0x0F, 0x2A, 0xC0, 0xC3]);
    offset
}

#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
mod tests {
    use super::super::runtime::ExecutableMemory;
    use super::{
        CodeOffset, EvalContext, JitResult, NativeAssignmentCoverage, NativeCurrentDependencies,
        NativeEntryOffsets, NativeEntryStarts, NativeModel, NativeNoiseEntries,
        NativeRequiredStorage, append_test_value_stub,
    };
    use std::sync::{Arc, Barrier};

    #[test]
    fn native_model_entry_points_are_not_optional() {
        let model = NativeModel::new_for_test(2, 1, vec![1], vec![0]);
        assert_eq!(model.chunk_count(), 1);
        assert_eq!(model.plan_stats().parameter_default_entry_points, 0);
        assert_eq!(model.plan_stats().static_condition_entry_points, 1);
        assert_eq!(model.native_stamp_count(), 1);
        assert_eq!(model.plan_stats().jacobian_entry_points, 1);
        assert_eq!(model.plan_stats().reactive_jacobian_entry_points, 0);
        assert_eq!(model.plan_stats().total_entry_points(), 4);
        assert!(model.code_size_bytes() > 0);
    }

    #[test]
    fn native_model_tracks_reactive_jacobian_entry_points_separately() {
        let model = NativeModel::new_for_test(2, 1, vec![1], vec![1]);

        assert_eq!(model.plan_stats().reactive_jacobian_entry_points, 1);
        assert_eq!(
            model
                .run_stamp_value(0, &empty_eval_context(), std::ptr::null())
                .expect("stamp value entry"),
            1.0
        );
        assert_eq!(
            model
                .run_jacobian(0, 0, &empty_eval_context(), std::ptr::null())
                .expect("Jacobian entry"),
            2.0
        );
        assert_eq!(
            model
                .run_reactive_jacobian(0, 0, &empty_eval_context(), std::ptr::null())
                .expect("reactive-Jacobian entry"),
            3.0
        );
    }

    #[test]
    fn native_model_calls_entry_points_from_owned_image() {
        let mut bytes = vec![0xC3]; // assignment: ret
        let stamp_entry = append_test_value_stub(&mut bytes, 1);
        let jacobian_entry = append_test_value_stub(&mut bytes, 2);
        let reactive_jacobian_entry = append_test_value_stub(&mut bytes, 3);
        let image = ExecutableMemory::allocate(&bytes).expect("allocate native test image");
        let model = NativeModel::from_executable_image(
            0,
            0,
            image,
            NativeEntryOffsets {
                assignment: Some(CodeOffset::new(0)),
                prelude: None,
                post_assignment: None,
                evaluation_kernel: None,
                stamp_kernel: None,
                parameter_defaults: vec![],
                static_conditions: vec![Some(stamp_entry)],
                stamp_values: vec![stamp_entry],
                limiter_corrections: vec![None],
                jacobians: vec![vec![jacobian_entry]],
                reactive_jacobians: vec![vec![reactive_jacobian_entry]],
                noise_psd: vec![],
                noise_exponents: vec![],
                setup: Default::default(),
            },
        )
        .expect("publish owned native model");

        let ctx = empty_eval_context();
        model.run_assignments(&ctx, std::ptr::null_mut());
        assert_eq!(
            model.run_static_condition(0, &ctx, std::ptr::null()),
            Some(1.0)
        );
        assert_eq!(
            model
                .run_stamp_value(0, &ctx, std::ptr::null())
                .expect("stamp value entry"),
            1.0
        );
        assert_eq!(
            model
                .run_jacobian(0, 0, &ctx, std::ptr::null())
                .expect("Jacobian entry"),
            2.0
        );
        assert_eq!(
            model
                .run_reactive_jacobian(0, 0, &ctx, std::ptr::null())
                .expect("reactive-Jacobian entry"),
            3.0
        );
        assert_eq!(model.native_stamp_count(), 1);
        assert_eq!(model.plan_stats().jacobian_entry_points, 1);
        assert_eq!(model.plan_stats().reactive_jacobian_entry_points, 1);
    }

    #[test]
    fn native_model_shared_image_survives_parallel_entrypoint_calls() {
        let model = Arc::new(NativeModel::new_for_test(2, 1, vec![1], vec![1]));
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();

        for _ in 0..8 {
            let model = Arc::clone(&model);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let ctx = empty_eval_context();
                barrier.wait();
                for _ in 0..2048 {
                    model.run_assignments(&ctx, std::ptr::null_mut());
                    assert_eq!(
                        model
                            .run_stamp_value(0, &ctx, std::ptr::null())
                            .expect("stamp value entry"),
                        1.0
                    );
                    assert_eq!(
                        model
                            .run_jacobian(0, 0, &ctx, std::ptr::null())
                            .expect("Jacobian entry"),
                        2.0
                    );
                    assert_eq!(
                        model
                            .run_reactive_jacobian(0, 0, &ctx, std::ptr::null())
                            .expect("reactive-Jacobian entry"),
                        3.0
                    );
                }
            }));
        }

        for handle in handles {
            handle.join().expect("native entrypoint worker completed");
        }
    }

    #[test]
    fn native_model_required_entry_lookups_return_none_when_stale() {
        let model = NativeModel::new_for_test(2, 1, vec![1], vec![1]);
        let ctx = empty_eval_context();

        assert!(model.run_stamp_value(1, &ctx, std::ptr::null()).is_none());
        assert!(model.run_jacobian(0, 1, &ctx, std::ptr::null()).is_none());
        assert!(model.run_jacobian(1, 0, &ctx, std::ptr::null()).is_none());
        assert!(
            model
                .run_reactive_jacobian(0, 1, &ctx, std::ptr::null())
                .is_none()
        );
        assert!(
            model
                .run_reactive_jacobian(1, 0, &ctx, std::ptr::null())
                .is_none()
        );
        assert!(model.run_noise_psd(0, &ctx, std::ptr::null()).is_none());

        assert!(model.static_condition_branch_unknowns(1).is_none());
        assert!(model.stamp_value_current_pairs(1).is_none());
        assert!(model.stamp_value_prior_currents(1).is_none());
        assert!(model.stamp_value_branch_unknowns(1).is_none());
        assert!(model.jacobian_current_pairs(0, 1).is_none());
        assert!(model.jacobian_prior_currents(1, 0).is_none());
        assert!(model.jacobian_branch_unknowns(1, 0).is_none());
        assert!(model.reactive_jacobian_current_pairs(0, 1).is_none());
        assert!(model.reactive_jacobian_prior_currents(1, 0).is_none());
        assert!(model.reactive_jacobian_branch_unknowns(1, 0).is_none());
        assert!(model.noise_psd_current_pairs(0).is_none());
        assert!(model.noise_psd_prior_currents(0).is_none());
        assert!(model.noise_psd_branch_unknowns(0).is_none());
        assert!(model.noise_exponent_current_pairs(0).is_none());
        assert!(model.noise_exponent_prior_currents(0).is_none());
        assert!(model.noise_exponent_branch_unknowns(0).is_none());
    }

    #[test]
    fn native_model_rejects_entry_offsets_outside_owned_image() {
        let image = ExecutableMemory::allocate(&[0xC3]).expect("allocate native test image");
        let error = NativeModel::from_executable_image(
            0,
            0,
            image,
            NativeEntryOffsets {
                assignment: Some(CodeOffset::new(1)),
                prelude: None,
                post_assignment: None,
                evaluation_kernel: None,
                stamp_kernel: None,
                parameter_defaults: vec![],
                static_conditions: vec![],
                stamp_values: vec![],
                limiter_corrections: Vec::new(),
                jacobians: vec![],
                reactive_jacobians: vec![],
                noise_psd: vec![],
                noise_exponents: vec![],
                setup: Default::default(),
            },
        )
        .expect_err("entry at image length must be rejected");

        assert!(error.to_string().contains("entry offset"));
        assert!(error.to_string().contains("no interpreter fallback"));
    }

    #[test]
    fn native_model_rejects_entry_offsets_not_recorded_as_function_starts() {
        let image =
            ExecutableMemory::allocate(&[0xC3, 0x90, 0xC3]).expect("allocate native test image");
        let entries = NativeEntryOffsets {
            assignment: Some(CodeOffset::new(0)),
            prelude: None,
            post_assignment: None,
            evaluation_kernel: None,
            stamp_kernel: None,
            parameter_defaults: vec![],
            static_conditions: vec![None],
            stamp_values: vec![CodeOffset::new(1)],
            limiter_corrections: vec![None],
            jacobians: vec![vec![]],
            reactive_jacobians: vec![vec![]],
            noise_psd: vec![],
            noise_exponents: vec![],
            setup: Default::default(),
        };
        let dependencies = NativeModel::empty_current_dependencies(&entries);

        let error = NativeModel::from_executable_image_with_dependencies(
            0,
            0,
            0,
            0,
            0,
            entries.stamp_values.len(),
            image,
            entries,
            NativeEntryStarts::new(vec![CodeOffset::new(0)]),
            dependencies,
            NativeRequiredStorage::default(),
            NativeAssignmentCoverage::ObservableVariables,
            NativeNoiseEntries::default(),
        )
        .expect_err("entry inside image but outside recorded function starts must be rejected");

        let message = error.to_string();
        assert!(
            message.contains("not recorded as a native function start"),
            "unexpected error: {message}"
        );
        assert!(message.contains("no interpreter fallback"));
    }

    #[test]
    fn native_model_rejects_parameter_default_shape_mismatch() {
        let image = ExecutableMemory::allocate(&[0xC3]).expect("allocate native test image");
        let error = NativeModel::from_executable_image(
            0,
            1,
            image,
            NativeEntryOffsets {
                assignment: Some(CodeOffset::new(0)),
                prelude: None,
                post_assignment: None,
                evaluation_kernel: None,
                stamp_kernel: None,
                parameter_defaults: vec![],
                static_conditions: vec![],
                stamp_values: vec![],
                limiter_corrections: Vec::new(),
                jacobians: vec![],
                reactive_jacobians: vec![],
                noise_psd: vec![],
                noise_exponents: vec![],
                setup: Default::default(),
            },
        )
        .expect_err("missing parameter-default slot must be rejected");

        assert!(error.to_string().contains("parameter-default entry shape"));
        assert!(error.to_string().contains("no interpreter fallback"));
    }

    #[test]
    fn native_model_rejects_jacobian_stamp_shape_mismatch() {
        let mut entries = one_stamp_entries();
        entries.jacobians.clear();

        let error = publish_test_model(0, 0, entries)
            .expect_err("missing jacobian row must fail at native model boundary");

        assert!(error.to_string().contains("jacobian entry shape"));
        assert!(error.to_string().contains("no interpreter fallback"));
    }

    #[test]
    fn native_model_rejects_reactive_jacobian_stamp_shape_mismatch() {
        let mut entries = one_stamp_entries();
        entries.reactive_jacobians.clear();

        let error = publish_test_model(0, 0, entries)
            .expect_err("missing reactive jacobian row must fail at native model boundary");

        assert!(error.to_string().contains("reactive-jacobian entry shape"));
        assert!(error.to_string().contains("no interpreter fallback"));
    }

    #[test]
    fn native_model_rejects_terminal_pair_dependency_outside_compiled_terminals() {
        let entries = one_stamp_entries();
        let mut dependencies = NativeModel::empty_current_dependencies(&entries);
        dependencies.stamp_values[0].push(0);

        let error = publish_test_model_with_dependencies(0, 0, entries, dependencies)
            .expect_err("invalid terminal-pair dependency must fail before dispatch");

        assert!(
            error
                .to_string()
                .contains("terminal-pair current dependency 0")
        );
        assert!(error.to_string().contains("compiled terminal count 0"));
    }

    #[test]
    fn native_model_rejects_prior_current_dependency_outside_compiled_stamps() {
        let entries = one_stamp_entries();
        let mut dependencies = NativeModel::empty_current_dependencies(&entries);
        dependencies.stamp_value_prior_currents[0].push(1);

        let error = publish_test_model_with_dependencies(0, 0, entries, dependencies)
            .expect_err("invalid prior current dependency must fail before dispatch");

        let message = error.to_string();
        assert!(message.contains("prior contribution current dependency 1"));
        assert!(message.contains("compiled contribution current count 1"));
    }

    #[test]
    fn native_model_rejects_branch_unknown_dependency_outside_compiled_unknowns() {
        let entries = one_stamp_entries();
        let mut dependencies = NativeModel::empty_current_dependencies(&entries);
        dependencies.stamp_value_branch_unknowns[0].push(0);

        let error = publish_test_model_with_dependencies(0, 0, entries, dependencies)
            .expect_err("invalid branch-current dependency must fail before dispatch");

        assert!(
            error
                .to_string()
                .contains("branch-current unknown dependency 0")
        );
        assert!(
            error
                .to_string()
                .contains("compiled branch-current unknown count 0")
        );
    }

    fn one_stamp_entries() -> NativeEntryOffsets {
        NativeEntryOffsets {
            assignment: Some(CodeOffset::new(0)),
            prelude: None,
            post_assignment: None,
            evaluation_kernel: None,
            stamp_kernel: None,
            parameter_defaults: vec![],
            static_conditions: vec![None],
            stamp_values: vec![CodeOffset::new(0)],
            limiter_corrections: vec![None],
            jacobians: vec![vec![]],
            reactive_jacobians: vec![vec![]],
            noise_psd: vec![],
            noise_exponents: vec![],
            setup: Default::default(),
        }
    }

    fn publish_test_model(
        num_terminals: usize,
        num_branch_unknowns: usize,
        entries: NativeEntryOffsets,
    ) -> JitResult<NativeModel> {
        let dependencies = NativeModel::empty_current_dependencies(&entries);
        publish_test_model_with_dependencies(
            num_terminals,
            num_branch_unknowns,
            entries,
            dependencies,
        )
    }

    fn publish_test_model_with_dependencies(
        num_terminals: usize,
        num_branch_unknowns: usize,
        entries: NativeEntryOffsets,
        dependencies: NativeCurrentDependencies,
    ) -> JitResult<NativeModel> {
        let image = ExecutableMemory::allocate(&[0xC3]).expect("allocate native test image");
        let entry_starts = NativeEntryStarts::from_entries(&entries);
        NativeModel::from_executable_image_with_dependencies(
            num_terminals,
            0,
            0,
            0,
            num_branch_unknowns,
            entries.stamp_values.len(),
            image,
            entries,
            entry_starts,
            dependencies,
            NativeRequiredStorage::default(),
            NativeAssignmentCoverage::ObservableVariables,
            NativeNoiseEntries::default(),
        )
    }

    fn empty_eval_context() -> EvalContext {
        EvalContext {
            voltages: std::ptr::null(),
            internal_voltages: std::ptr::null(),
            params: std::ptr::null(),
            branch_currents: std::ptr::null(),
            branch_currents_len: 0,
            currents: std::ptr::null(),
            currents_len: 0,
            num_terminals: 0,
            port_connected: std::ptr::null(),
            port_connected_len: 0,
            temperature: 0.0,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            time: 0.0,
            timestep: 0.0,
            state_prev: std::ptr::null(),
            state_values: std::ptr::null_mut(),
            state_initialized: std::ptr::null_mut(),
            state_initialized_len: 0,
            lookup_tables: std::ptr::null(),
            lookup_tables_len: 0,
            laplace_filters: std::ptr::null_mut(),
            laplace_filters_len: 0,
            param_given: std::ptr::null(),
            param_given_len: 0,
            branch_unknowns: std::ptr::null(),
            analysis_type: 0,
            analysis_phase: rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            multiplicity: 1.0,
            zi_filters: std::ptr::null_mut(),
            zi_filters_len: 0,
            transition_filters: std::ptr::null_mut(),
            transition_filters_len: 0,
            slew_filters: std::ptr::null_mut(),
            slew_filters_len: 0,
            delay_buffers: std::ptr::null_mut(),
            delay_buffers_len: 0,
            cross_detectors: std::ptr::null_mut(),
            cross_detectors_len: 0,
            state_prev_len: 0,
            state_values_len: 0,
            timer_event_bound: std::ptr::null_mut(),
            analysis_initial_step: 0,
            analysis_final_step: 0,
            state_older: std::ptr::null(),
            state_older_len: 0,
            state_derivatives: std::ptr::null_mut(),
            state_derivatives_len: 0,
            state_derivatives_prev: std::ptr::null(),
            state_derivatives_prev_len: 0,
            integration_derivative_scale: 0.0,
            integration_previous_value_scale: 0.0,
            integration_older_value_scale: 0.0,
            integration_previous_derivative_scale: 0.0,
            integration_active: 0,
            limiter_active: std::ptr::null_mut(),
            limiting_enabled: 0,
            runtime_status: Default::default(),
            state_candidate_valid: std::ptr::null_mut(),
            state_candidate_valid_len: 0,
            state_older_candidate: std::ptr::null_mut(),
            state_older_candidate_len: 0,
            idtmod_origins: std::ptr::null_mut(),
            state_integration: std::ptr::null(),
            gear_derivatives: std::ptr::null(),
            timer_accepted_time: 0.0,
            timer_firings: std::ptr::null_mut(),
            evaluation_state_inputs: std::ptr::null(),
            evaluation_state_inputs_len: 0,
            analog_occurrences: std::ptr::null_mut(),
            event_deferral: std::ptr::null_mut(),
            analog_system: std::ptr::null_mut(),
            analog_files: std::ptr::null_mut(),
            prelude_slots: std::ptr::null_mut(),
            prelude_slots_len: 0,
            analog_effects: std::ptr::null_mut(),
            simulation_parameters: &crate::native::abi::DEFAULT_SIMULATION_PARAMETERS,
            static_dae_probe: 0,
            small_signal_tape: std::ptr::null_mut(),
            periodic_frame: std::ptr::null_mut(),
            charge_ledger: std::ptr::null_mut(),
        }
    }
}
