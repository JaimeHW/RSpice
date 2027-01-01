//! Verilog-A Device Interface
//!
//! This module provides the runtime device interface for compiled Verilog-A models.
//! Devices can be instantiated in a circuit and stamped into the solver matrix.
//!
//! # Architecture
//!
//! ```text
//! CompiledModel (bytecode) + VmContext (runtime state)
//!         ↓
//! VerilogADevice (instance in circuit)
//!         ↓
//! stamp() → Matrix + RHS
//! ```
//!
//! # Native Compilation
//!
//! When the `native` feature is enabled, model construction requires a complete
//! native JIT image. Unsupported native compilation returns a typed error rather
//! than silently running the bytecode VM interpreter.
//!
//! Production circuit-builder flows that enable native Verilog-A carry the
//! canonical IR artifact and construct devices through
//! [`VerilogADevice::try_new_with_parameters_and_control`]. The
//! direct [`VerilogADevice::try_new`](crate::device::VerilogADevice::try_new)
//! constructor has no canonical artifact to consume, so under normal `native`
//! builds it fails closed instead of compiling from bytecode. Bytecode-native
//! construction is available only behind the internal
//! `native-bytecode-contract-tests` feature for backend contract tests.
//!
//! The native path is a performance backend, not a separate public ABI. Keep all
//! raw-pointer and Send/Sync safety reasoning in the native module and require a
//! targeted audit before expanding that boundary.

mod ddt_history;
mod delay;
mod event_landing;
pub(crate) mod linear;
mod model_facts;
mod pole_zero;
mod rate_limit;
#[cfg(all(test, feature = "native"))]
mod rollback_tests;
mod setup;
mod verified_artifact;
#[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
mod vm_prefix;
pub use ddt_history::DdtHistory;
pub use delay::DelayDriver;
pub use linear::{FixedStampInputs, LinearEquations};
pub use pole_zero::{PzMethod, PzOperator, PzStudyDescriptor};
pub(crate) use setup::SetupValue;
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) use setup::parameter_operands;
pub use verified_artifact::VerifiedArtifact;

use crate::canonical_ir::CanonicalIrArtifact;
#[cfg(all(
    not(feature = "native"),
    not(all(feature = "wasm-jit", target_arch = "wasm32"))
))]
use crate::codegen::BytecodeProgram;
use crate::codegen::{AssignmentStep, CompiledModel, Instruction, StampIndex};
#[cfg(feature = "native")]
use crate::native::cache::{NativeCompileCache, NativeCompileCacheKey, NativeCompileRole};
use crate::vm::{CURRENT_PAIR_GROUND, Shared, Vm, VmAcceptedCheckpoint, VmContext, VmError, share};
#[cfg(feature = "native")]
use crate::vm::{terminal_pair_current_endpoints, terminal_pair_current_len};
use smol_str::SmolStr;

/// One resettable integral's compiler-owned variables and companion.
/// Resolve the assignment once, independently of the order in which
/// nested operators and their derivative programs acquired state slots.
#[derive(Debug)]
struct IntegralReset {
    initial: usize,
    reset: usize,
    origin: usize,
    state: usize,
}

impl IntegralReset {
    fn bind(model: &CompiledModel, origin: usize) -> Option<Self> {
        fn state(steps: &[AssignmentStep], total: usize, initial: usize) -> Option<usize> {
            steps.iter().find_map(|step| match step {
                AssignmentStep::Assign(a) if a.var_index == total => a
                    .program
                    .instructions
                    .windows(2)
                    .find_map(|pair| match pair {
                        [Instruction::PushVariable(ic), Instruction::IdtState(slot)]
                            if *ic == initial =>
                        {
                            Some(*slot)
                        }
                        _ => None,
                    }),
                AssignmentStep::Loop { body, .. } | AssignmentStep::Initialization { body, .. } => {
                    state(body, total, initial)
                }
                _ => None,
            })
        }
        let [initial, reset, total] =
            crate::semantic::integral_temporaries(&model.variable_names, origin)?;
        Some(Self {
            initial,
            reset,
            origin,
            state: state(&model.assignment_steps, total, initial)?,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EventImage {
    Deferred,
    Outgoing,
    TimerSchedule,
}

/// Static bytecode facts only. Accepted values, origins, and histories belong
/// to the individual instance, including when it reuses a checked artifact.
#[derive(Debug)]
struct RuntimeStateLayout {
    max_state: Option<usize>,
    max_delay_buffer: Option<usize>,
    max_transition_filter: Option<usize>,
    max_slew_filter: Option<usize>,
    max_cross_detector: Option<usize>,
    max_timer: Option<usize>,
    timer_instructions: usize,
    canonical_timers: std::sync::OnceLock<bool>,
    timer_reads_variables: bool,
    integral_slots: Box<[usize]>,
    integral_resets: Box<[IntegralReset]>,
    idtmod_slots: Box<[usize]>,
}

impl RuntimeStateLayout {
    fn of(model: &CompiledModel) -> Self {
        #[inline]
        fn update_max(max_slot: &mut Option<usize>, idx: usize) {
            *max_slot = Some(max_slot.map_or(idx, |prev| prev.max(idx)));
        }

        let mut integral_slots = std::collections::BTreeSet::new();
        let mut idtmod_slots = std::collections::BTreeSet::new();
        let mut max_state = None;
        let mut max_delay_buffer = None;
        let mut max_transition_filter = None;
        let mut max_slew_filter = None;
        let mut max_cross_detector = None;
        let mut max_timer = None;
        let mut timer_instructions = 0;
        let mut timer_reads_variables = false;

        let mut scan_program = |program: &crate::codegen::BytecodeProgram| {
            let mut has_timer = false;
            for instruction in &program.instructions {
                match instruction {
                    Instruction::IdtModState(slot) | Instruction::IdtModDerivativeState(slot) => {
                        idtmod_slots.insert(*slot);
                        integral_slots.insert(*slot);
                    }
                    Instruction::IdtState(slot) | Instruction::IdtDerivativeState(slot) => {
                        integral_slots.insert(*slot);
                    }
                    _ => {}
                }
                match instruction {
                    Instruction::DdtState(idx)
                    | Instruction::IdtState(idx)
                    | Instruction::IdtModState(idx)
                    | Instruction::DdtDerivativeState(idx)
                    | Instruction::IdtDerivativeState(idx)
                    | Instruction::IdtModDerivativeState(idx)
                    | Instruction::LimitState(idx)
                    | Instruction::NamedLimiterPrevious(idx)
                    | Instruction::NamedLimiterStore(idx) => update_max(&mut max_state, *idx),
                    Instruction::AbsDelayState(idx)
                    | Instruction::AbsDelayStateMax(idx)
                    | Instruction::AbsDelayStateMixedDerivative(idx)
                    | Instruction::AbsDelayStateDerivative(idx)
                    | Instruction::AbsDelayStateMixedDerivativeMax(idx)
                    | Instruction::AbsDelayStateDerivativeMax(idx) => {
                        update_max(&mut max_delay_buffer, *idx)
                    }
                    Instruction::TransitionState(idx)
                    | Instruction::TransitionStateDerivative(idx) => {
                        update_max(&mut max_transition_filter, *idx)
                    }
                    Instruction::SlewState(idx) | Instruction::SlewStateDerivative(idx) => {
                        update_max(&mut max_slew_filter, *idx)
                    }
                    Instruction::CrossState(idx)
                    | Instruction::AboveState(idx)
                    | Instruction::LastCrossingState(idx) => {
                        update_max(&mut max_cross_detector, *idx)
                    }
                    Instruction::TimerState(site) => {
                        update_max(&mut max_timer, *site);
                        timer_instructions += 1;
                        has_timer = true;
                    }
                    _ => {}
                }
            }
            // A timer whose operands are constants or instance parameters
            // has already advertised its next event. Scan an OR of many
            // timers only once.
            if has_timer && !timer_reads_variables {
                timer_reads_variables = program.instructions.iter().any(|op| {
                    matches!(
                        op,
                        Instruction::PushVariable(_)
                            | Instruction::PushVariableDyn(_)
                            | Instruction::PushDiscreteVariableDyn(_)
                            | Instruction::PushPackedVariableDyn(_)
                    )
                });
            }
        };

        fn scan_steps(
            steps: &[crate::codegen::AssignmentStep],
            scan_program: &mut impl FnMut(&crate::codegen::BytecodeProgram),
        ) {
            for step in steps {
                match step {
                    crate::codegen::AssignmentStep::Initialization { body, .. } => {
                        scan_steps(body, scan_program)
                    }
                    crate::codegen::AssignmentStep::Task(task) => {
                        task.expressions().for_each(&mut *scan_program)
                    }
                    crate::codegen::AssignmentStep::Assign(assignment) => {
                        scan_program(&assignment.program);
                    }
                    crate::codegen::AssignmentStep::AssignIndexed { index, value, .. } => {
                        scan_program(index);
                        scan_program(value);
                    }
                    crate::codegen::AssignmentStep::Loop { condition, body } => {
                        scan_program(condition);
                        scan_steps(body, scan_program);
                    }
                }
            }
        }

        for parameter in &model.parameters {
            if let Some(program) = &parameter.default_program {
                scan_program(program);
            }
        }

        scan_steps(&model.assignment_steps, &mut scan_program);
        scan_steps(&model.noise_assignment_steps, &mut scan_program);

        for stamp in &model.stamp_programs {
            if let Some(condition) = &stamp.static_condition {
                scan_program(condition);
            }
            scan_program(&stamp.value_program);
            if let Some(program) = &stamp.limiter_correction {
                scan_program(program);
            }
            for jac in &stamp.jacobian_programs {
                scan_program(&jac.program);
            }
            for jac in &stamp.reactive_jacobians {
                scan_program(&jac.program);
            }
        }

        for source in &model.noise_sources {
            scan_program(&source.psd_program);
            if let Some(program) = &source.exponent_program {
                scan_program(program);
            }
            for injection in &source.injections {
                scan_program(&injection.gain_program);
            }
        }

        Self {
            max_state,
            max_delay_buffer,
            max_transition_filter,
            max_slew_filter,
            max_cross_detector,
            max_timer,
            timer_instructions,
            canonical_timers: std::sync::OnceLock::new(),
            timer_reads_variables,
            integral_slots: integral_slots.into_iter().collect(),
            integral_resets: model
                .evaluation_input_variables
                .iter()
                .filter_map(|&origin| IntegralReset::bind(model, origin))
                .collect(),
            idtmod_slots: idtmod_slots.into_iter().collect(),
        }
    }

    /// Check the emitted upper bound before any per-site allocation. A raw
    /// bytecode load also bounds the metadata by the instruction count.
    fn timer_sites(
        &self,
        model: &CompiledModel,
        artifact: Option<&CanonicalIrArtifact>,
    ) -> Result<usize, VmError> {
        use crate::canonical_ir::{
            CanonicalStateFamily, CanonicalStateLayout, CanonicalStateOperator, HirExprKind,
        };
        let Some(last) = self.max_timer else {
            return Ok(0);
        };
        let flags = model.timer_explicit_tolerances.as_deref().ok_or_else(|| {
            VmError::InvalidRuntimeConfiguration(
                "missing timer tolerance metadata; recompile the model".into(),
            )
        })?;
        let count = flags.len();
        if last >= count || (artifact.is_none() && count > self.timer_instructions) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "timer slot {last} is outside the module's {count} timer sites"
            )));
        }
        // Check the persisted mask once per shared model against the executed
        // HIR sites. No second mask is needed by canonical devices.
        if let Some(artifact) = artifact
            && !*self.canonical_timers.get_or_init(|| {
                let layout = CanonicalStateLayout::from_hir(&artifact.hir);
                if layout.family_len(CanonicalStateFamily::TimerEvent) != count {
                    return false;
                }
                let expressions = &artifact.hir.expressions;
                layout.sites().iter().all(|site| {
                    if site.kind != CanonicalStateOperator::Timer {
                        return true;
                    }
                    let (HirExprKind::Call { args, .. }
                    | HirExprKind::SystemFunction { args, .. }) =
                        &expressions[usize::from(site.operator)].kind
                    else {
                        return false;
                    };
                    let specified = args.get(2).is_some_and(|tolerance| {
                        !matches!(
                            expressions[usize::from(*tolerance)].kind,
                            HirExprKind::NullArgument
                        )
                    });
                    flags[site.slot as usize] == specified
                })
            })
        {
            return Err(VmError::InvalidRuntimeConfiguration(
                "timer tolerance metadata does not match the canonical timer sites".into(),
            ));
        }
        Ok(count)
    }

    fn allocate(&self, context: &mut VmContext, model: &CompiledModel) -> Result<(), VmError> {
        #[inline]
        fn required_slot_count(label: &str, max_idx: usize) -> Result<usize, VmError> {
            max_idx.checked_add(1).ok_or_else(|| {
                VmError::NativeJit(format!(
                    "native JIT {label} runtime state slot index {max_idx} cannot be represented; no interpreter fallback"
                ))
            })
        }

        for &slot in &self.idtmod_slots {
            context.idtmod_origins.entry(slot).or_default();
        }
        if let Some(max_idx) = self.max_state {
            context.allocate_states(required_slot_count("state-value", max_idx)?);
        }
        if let Some(max_idx) = self.max_delay_buffer {
            context.allocate_delay_buffers(required_slot_count("delay-buffer", max_idx)?);
        }
        if let Some(max_idx) = self.max_transition_filter {
            context.allocate_transition_filters(required_slot_count("transition-filter", max_idx)?);
        }
        for (slot, &tolerance) in model.transition_tolerances.iter().enumerate() {
            let filter = context.transition_filters.get_mut(slot).ok_or_else(|| {
                VmError::InvalidRuntimeOperation(format!(
                    "missing transition filter {slot} for time_tol"
                ))
            })?;
            if tolerance.is_some_and(|seconds| !seconds.is_finite() || seconds < 0.0) {
                return Err(VmError::InvalidRuntimeOperation(format!(
                    "invalid transition time_tol at slot {slot}"
                )));
            }
            filter.set_time_tolerance(tolerance);
        }
        if let Some(max_idx) = self.max_slew_filter {
            context.allocate_slew_filters(required_slot_count("slew-filter", max_idx)?);
        }
        if let Some(max_idx) = self.max_cross_detector {
            context.allocate_cross_detectors(required_slot_count("cross-detector", max_idx)?);
        }

        Ok(())
    }
}

/// Identity of each runtime slot/table addressed by a compiled image or
/// an accepted-state checkpoint.
///
/// Canonical MIR authenticates the equations, but derivative-shadow variables
/// and several bytecode-era runtime tables are materialized only in
/// [`CompiledModel`].  Their exact order is therefore part of the executable
/// ABI and must participate in cross-allocation cache reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompiledModelLayoutIdentity(pub(crate) blake3::Hash);

pub(crate) fn compiled_model_layout_identity(model: &CompiledModel) -> CompiledModelLayoutIdentity {
    fn usize_field(hasher: &mut blake3::Hasher, value: usize) {
        hasher.update(&(value as u64).to_le_bytes());
    }

    fn string_field(hasher: &mut blake3::Hasher, value: &str) {
        usize_field(hasher, value.len());
        hasher.update(value.as_bytes());
    }

    fn stamp_index(hasher: &mut blake3::Hasher, index: &StampIndex) {
        let (tag, slot) = match index {
            StampIndex::Terminal(slot) => (0_u8, *slot),
            StampIndex::Internal(slot) => (1, *slot),
            StampIndex::Branch(slot) => (2, *slot),
            StampIndex::Ground => (3, 0),
        };
        hasher.update(&[tag]);
        usize_field(hasher, slot);
    }

    fn assignment_layout(hasher: &mut blake3::Hasher, steps: &[AssignmentStep]) {
        usize_field(hasher, steps.len());
        for step in steps {
            match step {
                AssignmentStep::Initialization { phase, body } => {
                    hasher.update(&[4, *phase as u8]);
                    assignment_layout(hasher, body);
                }
                AssignmentStep::Task(task) => {
                    hasher.update(&[3]);
                    hasher.update(&task.site.to_le_bytes());
                    // The serialized task includes kind, typed arguments,
                    // guards, source identity, and execution phase.
                    string_field(
                        hasher,
                        &serde_json::to_string(task).expect("serializable task"),
                    );
                }
                AssignmentStep::Assign(assignment) => {
                    hasher.update(&[0]);
                    usize_field(hasher, assignment.var_index);
                }
                AssignmentStep::AssignIndexed {
                    base, len, lower, ..
                } => {
                    hasher.update(&[1]);
                    usize_field(hasher, *base);
                    usize_field(hasher, *len);
                    hasher.update(&lower.to_le_bytes());
                }
                AssignmentStep::Loop { body, .. } => {
                    hasher.update(&[2]);
                    assignment_layout(hasher, body);
                }
            }
        }
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rspice-compiled-model-layout-v2\0");
    hasher.update(&[model.limexp as u8]);
    if model.row_charges.is_some() {
        // The same source and MIR can also use per-site histories.
        hasher.update(b"terminal-charges\0");
    }

    usize_field(&mut hasher, model.num_terminals);
    usize_field(&mut hasher, model.terminal_names.len());
    for name in &model.terminal_names {
        string_field(&mut hasher, name);
    }

    usize_field(&mut hasher, model.parameters.len());
    for parameter in &model.parameters {
        string_field(&mut hasher, &parameter.name);
        hasher.update(&[
            u8::from(parameter.is_integer),
            u8::from(parameter.is_array),
            u8::from(parameter.is_public),
            u8::from(parameter.instance_string.is_some()),
        ]);
        if let Some(input) = &parameter.instance_string {
            string_field(&mut hasher, &input.suffix);
            usize_field(&mut hasher, input.values.len());
            for value in &input.values {
                string_field(&mut hasher, value);
            }
        }
    }

    usize_field(&mut hasher, model.num_variables);
    usize_field(&mut hasher, model.variable_names.len());
    for name in &model.variable_names {
        string_field(&mut hasher, name);
    }
    usize_field(&mut hasher, model.event_state_variables.len());
    for slot in &model.event_state_variables {
        usize_field(&mut hasher, *slot);
    }
    if let Some(flags) = &model.timer_explicit_tolerances {
        hasher.update(b"timer-tolerances\0");
        usize_field(&mut hasher, flags.len());
        for &explicit in flags.iter() {
            hasher.update(&[u8::from(explicit)]);
        }
    }
    if !model.integration_tolerances.is_empty() {
        hasher.update(b"integration-tolerances\0");
        usize_field(&mut hasher, model.integration_tolerances.len());
        for control in &model.integration_tolerances {
            usize_field(&mut hasher, control.slot);
            string_field(&mut hasher, control.operator.name());
        }
    }
    usize_field(&mut hasher, model.evaluation_input_variables.len());
    for &slot in &model.evaluation_input_variables {
        usize_field(&mut hasher, slot);
    }
    usize_field(&mut hasher, model.evaluation_input_derivatives.len());
    for &slot in &model.evaluation_input_derivatives {
        usize_field(&mut hasher, slot);
    }
    usize_field(&mut hasher, model.event_state_derivatives.len());
    for &slot in &model.event_state_derivatives {
        usize_field(&mut hasher, slot);
    }
    usize_field(&mut hasher, model.switch_branch_variables.len());
    for &slot in &model.switch_branch_variables {
        usize_field(&mut hasher, slot);
    }
    usize_field(&mut hasher, model.initialization_prologue_variables.len());
    for &slot in &model.initialization_prologue_variables {
        usize_field(&mut hasher, slot);
    }
    assignment_layout(&mut hasher, &model.assignment_steps);
    assignment_layout(&mut hasher, &model.noise_assignment_steps);

    usize_field(&mut hasher, model.internal_nodes);
    usize_field(&mut hasher, model.internal_state_nodes.len());
    for &node in &model.internal_state_nodes {
        usize_field(&mut hasher, node);
    }
    usize_field(&mut hasher, model.node_tolerances.len());
    for &(node, limits) in &model.node_tolerances {
        usize_field(&mut hasher, node);
        for bound in [limits.potential, limits.flow] {
            hasher.update(&bound.unwrap_or(-1.0).to_le_bytes());
        }
    }
    usize_field(&mut hasher, model.branch_sources.len());
    for source in &model.branch_sources {
        hasher.update(&[u8::from(source.declared_name.is_some())]);
        if let Some(name) = &source.declared_name {
            usize_field(&mut hasher, name.len());
            hasher.update(name.as_bytes());
        }
        stamp_index(&mut hasher, &source.pos);
        stamp_index(&mut hasher, &source.neg);
        hasher.update(&[u8::from(source.indirect)]);
    }

    usize_field(&mut hasher, model.stamp_programs.len());
    for stamp in &model.stamp_programs {
        usize_field(&mut hasher, stamp.stamp_locations.len());
        for location in &stamp.stamp_locations {
            stamp_index(&mut hasher, &location.row);
            stamp_index(&mut hasher, &location.col);
            hasher.update(&location.sign.to_bits().to_le_bytes());
        }
        usize_field(&mut hasher, stamp.jacobian_programs.len());
        for jacobian in &stamp.jacobian_programs {
            stamp_index(&mut hasher, &jacobian.row);
            stamp_index(&mut hasher, &jacobian.col);
            match jacobian.col_axis {
                crate::codegen::ColumnAxis::Node(slot) => {
                    hasher.update(&[0]);
                    usize_field(&mut hasher, slot);
                }
                crate::codegen::ColumnAxis::Branch(slot) => {
                    hasher.update(&[1]);
                    usize_field(&mut hasher, slot);
                }
            }
            hasher.update(&jacobian.sign.to_bits().to_le_bytes());
        }
        usize_field(&mut hasher, stamp.reactive_jacobians.len());
        for jacobian in &stamp.reactive_jacobians {
            stamp_index(&mut hasher, &jacobian.row);
            stamp_index(&mut hasher, &jacobian.col);
            match jacobian.col_axis {
                crate::codegen::ColumnAxis::Node(slot) => {
                    hasher.update(&[0]);
                    usize_field(&mut hasher, slot);
                }
                crate::codegen::ColumnAxis::Branch(slot) => {
                    hasher.update(&[1]);
                    usize_field(&mut hasher, slot);
                }
            }
            hasher.update(&jacobian.sign.to_bits().to_le_bytes());
        }
        usize_field(&mut hasher, stamp.branch_ordinal.unwrap_or(usize::MAX));
        hasher.update(&[
            u8::from(stamp.indirect),
            u8::from(stamp.static_condition.is_some()),
        ]);
    }

    usize_field(&mut hasher, model.lookup_tables.len());
    usize_field(&mut hasher, model.laplace_filters.len());
    usize_field(&mut hasher, model.zi_filters.len());
    usize_field(&mut hasher, model.zi_filter_definitions.len());
    hasher.update(&model.noise_process_schema.to_le_bytes());
    usize_field(&mut hasher, model.noise_sources.len());
    for source in &model.noise_sources {
        usize_field(&mut hasher, source.process_id);
        stamp_index(&mut hasher, &source.pos);
        stamp_index(&mut hasher, &source.neg);
        hasher.update(&[u8::from(source.is_current)]);
        usize_field(&mut hasher, source.branch_ordinal.unwrap_or(usize::MAX));
        usize_field(&mut hasher, source.program_idx);
        hasher.update(&[
            u8::from(source.exponent_program.is_some()),
            u8::from(source.table.is_some()),
        ]);
        usize_field(&mut hasher, source.injections.len());
        for injection in &source.injections {
            stamp_index(&mut hasher, &injection.pos);
            stamp_index(&mut hasher, &injection.neg);
            hasher.update(&[u8::from(injection.is_current)]);
            usize_field(&mut hasher, injection.branch_ordinal.unwrap_or(usize::MAX));
            usize_field(&mut hasher, injection.program_idx);
            hasher.update(&injection.rhs_sign.to_bits().to_le_bytes());
        }
    }

    CompiledModelLayoutIdentity(hasher.finalize())
}

/// The machine that runs a runtime-compiled Verilog-A device. See
/// [`VerilogADevice::RUNTIME_BACKEND`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeBackend {
    /// Host machine code (x86-64 or AArch64).
    NativeJit,
    /// WebAssembly compiled in the browser worker.
    WasmJit,
    /// The portable bytecode interpreter.
    Interpreter,
}

#[cfg(feature = "native")]
use crate::native::{NativeModel, NativeRequiredStorage, NativeStampKernelIo};
#[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
use crate::wasm_jit::{WasmJitExecutable, WasmJitExecutableEntry};

#[cfg(feature = "native")]
#[derive(Clone, Copy)]
enum NativeValueEntry {
    ParameterDefault(usize),
    StaticCondition(usize),
    StampValue(usize),
    LimiterCorrection(usize),
    Jacobian { stamp: usize, entry: usize },
    ReactiveJacobian { stamp: usize, entry: usize },
    NoisePsd(usize),
    NoiseExponent(usize),
}

#[cfg(test)]
mod runtime_checkpoint_codec_tests {
    use super::{RUNTIME_CHECKPOINT_STATE_VERSION, VerilogADeviceCheckpoint};
    use crate::laplace::LaplaceCheckpoint;
    use crate::vm::{
        DelayCheckpoint, DelayConfiguration, PendingTransitionCheckpoint, SlewCheckpoint,
        TransitionCheckpoint, TransitionSegmentCheckpoint, VmAcceptedCheckpoint,
    };

    fn checkpoint_with_slew_entries() -> VerilogADeviceCheckpoint {
        VerilogADeviceCheckpoint {
            instance_name: "x1".into(),
            model_name: "model".into(),
            source_digest: "0123456789abcdef".repeat(4).into(),
            shape_identity: "fedcba9876543210".repeat(4).into(),
            state_version: RUNTIME_CHECKPOINT_STATE_VERSION,
            ddt_history: Default::default(),
            integration_history: Vec::new(),
            accepted: VmAcceptedCheckpoint {
                time: 2.5,
                variables: vec![-0.0, f64::INFINITY],
                state_values_prev: vec![f64::from_bits(1)],
                state_values_older: vec![-f64::MIN_POSITIVE],
                state_derivatives_prev: vec![1.0 / 3.0],
                state_initialized: vec![true],
                idtmod_origins: Vec::new(),
                delay_buffers: vec![
                    DelayCheckpoint {
                        event_orders: Vec::new(),
                        left_limits: Vec::new(),
                        configuration: None,
                        samples: Vec::new(),
                    },
                    DelayCheckpoint {
                        event_orders: Vec::new(),
                        left_limits: Vec::new(),
                        configuration: Some(DelayConfiguration::Fixed { delay: 0.25 }),
                        samples: vec![(0.0, 1.0), (1.0, 2.0)],
                    },
                    DelayCheckpoint {
                        event_orders: Vec::new(),
                        left_limits: Vec::new(),
                        configuration: Some(DelayConfiguration::Bounded { max_delay: 2.0 }),
                        samples: vec![(0.5, -1.0), (2.0, 4.0)],
                    },
                ],
                transition_filters: vec![TransitionCheckpoint {
                    input: 3.0,
                    output: 1.5,
                    time: 2.5,
                    active: Some(TransitionSegmentCheckpoint {
                        origin_time: 1.0,
                        origin_value: 0.0,
                        destination: 3.0,
                        end_time: 4.0,
                        adjustment: None,
                    }),
                    pending: vec![
                        PendingTransitionCheckpoint {
                            start_time: 5.0,
                            destination: -1.0,
                            rise_time: 0.25,
                            fall_time: 0.5,
                        },
                        PendingTransitionCheckpoint {
                            start_time: 6.0,
                            destination: 2.0,
                            rise_time: 0.75,
                            fall_time: 1.0,
                        },
                    ],
                    initialized: true,
                }],
                slew_filters: vec![
                    SlewCheckpoint {
                        output: -0.0,
                        input: 0.0,
                        input_slope: 0.5,
                        prev_time: 1.25,
                        next_corner_time: None,
                        initialized: false,
                    },
                    SlewCheckpoint {
                        output: 3.5,
                        input: 4.25,
                        input_slope: -2.0,
                        prev_time: 2.5,
                        next_corner_time: Some(4.0),
                        initialized: true,
                    },
                ],
                cross_detectors: Vec::new(),
                laplace_filters: vec![LaplaceCheckpoint {
                    state: vec![-0.0, f64::MIN_POSITIVE],
                    older_state: vec![1.25, -2.5],
                    derivative: vec![3.0, -4.0],
                }],
                zi_filters: Vec::new(),
                timer_event_bound: Some(4.0),
                accepted_event_step: Some(3.5),
                analog_system: vec![1, 42, 2, (1 << 32) | 5, 0],
                // Not a multiple of eight bytes, and not all ASCII.
                analog_files: Some("[{\"name\":\"r\u{e9}sum\u{e9}.txt\"}]".into()),
            },
            prev_discontinuity: true,
        }
    }

    fn decode_version(
        state: &VerilogADeviceCheckpoint,
        version: u32,
    ) -> Result<VerilogADeviceCheckpoint, String> {
        let mut words = state.to_words();
        words[0] = u64::from(version);
        if version < 24 {
            assert!(state.integration_history.is_empty());
            assert_eq!(words.pop(), Some(0));
        }
        VerilogADeviceCheckpoint::from_words(
            state.instance_name.clone(),
            state.model_name.clone(),
            state.source_digest.clone(),
            state.shape_identity.clone(),
            &words,
        )
    }

    #[test]
    fn adjusted_transition_round_trips_and_older_unaffected_devices_still_load() {
        let mut state = checkpoint_with_slew_entries();
        assert!(
            decode_version(&state, 22)
                .unwrap_err()
                .contains("restart from time zero")
        );
        let segment = state.accepted.transition_filters[0]
            .active
            .as_mut()
            .unwrap();
        segment.adjustment = Some(crate::vm::TransitionAdjustment {
            reference: -1.0,
            width: 4.0,
        });
        assert_eq!(
            decode_version(&state, RUNTIME_CHECKPOINT_STATE_VERSION).unwrap(),
            state
        );
        state.accepted.transition_filters.clear();
        assert_eq!(decode_version(&state, 22).unwrap(), state);
    }

    #[test]
    fn version_21_upgrades_only_without_obsolete_timing_histories() {
        let decode = |state: &VerilogADeviceCheckpoint| decode_version(state, 21);
        let mut old = checkpoint_with_slew_entries();
        assert!(decode(&old).unwrap_err().contains("restart from time zero"));
        let slew = std::mem::take(&mut old.accepted.slew_filters);
        assert!(decode(&old).unwrap_err().contains("restart from time zero"));
        old.accepted.transition_filters.clear();
        assert_eq!(decode(&old).unwrap(), old);
        old.accepted.slew_filters = slew;
        assert!(decode(&old).unwrap_err().contains("restart from time zero"));
        old.accepted.slew_filters.clear();
        let zi = crate::zfilter::ZiFilter::new(vec![1.], vec![1.], 1.).unwrap();
        old.accepted.zi_filters.push(zi.checkpoint());
        assert!(decode(&old).unwrap_err().contains("restart from time zero"));
    }

    #[test]
    fn accepted_runtime_transport_sides_round_trip_exactly() {
        let mut checkpoint = checkpoint_with_slew_entries();
        checkpoint.accepted.delay_buffers[1].left_limits = vec![(0.0, -0.0), (1.0, 3.0)];
        let decode = |state: &VerilogADeviceCheckpoint| {
            VerilogADeviceCheckpoint::from_words(
                state.instance_name.clone(),
                state.model_name.clone(),
                state.source_digest.clone(),
                state.shape_identity.clone(),
                &state.to_words(),
            )
        };
        let restored = decode(&checkpoint).unwrap();
        assert_eq!(restored, checkpoint);
        assert_eq!(
            restored.accepted.delay_buffers[1].left_limits[0]
                .1
                .to_bits(),
            (-0.0_f64).to_bits()
        );
        for bad in [(0.5, 7.0), (1.0, f64::NAN), (0.0, 2.0)] {
            let mut invalid = checkpoint.clone();
            invalid.accepted.delay_buffers[1].left_limits[1] = bad;
            assert!(decode(&invalid).unwrap_err().contains("delay 1"));
        }
    }

    #[test]
    fn accepted_runtime_event_order_words_preserve_bounds() {
        let mut checkpoint = checkpoint_with_slew_entries();
        checkpoint.accepted.delay_buffers[1].left_limits = vec![(0.0, 1.0), (1.0, 2.0)];
        checkpoint.accepted.delay_buffers[1].event_orders = vec![(0.0, u32::MAX), (1.0, 2)];
        let decode = |words: &[u64]| {
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name.clone(),
                checkpoint.model_name.clone(),
                checkpoint.source_digest.clone(),
                checkpoint.shape_identity.clone(),
                words,
            )
        };
        let words = checkpoint.to_words();
        assert_eq!(decode(&words).unwrap(), checkpoint);
        let index = words
            .iter()
            .position(|word| *word == u64::from(u32::MAX))
            .unwrap();
        assert_eq!(
            words
                .iter()
                .filter(|word| **word == u64::from(u32::MAX))
                .count(),
            1
        );
        let mut invalid_words = words.clone();
        invalid_words[index] += 1;
        assert!(decode(&invalid_words).unwrap_err().contains("bound"));
        invalid_words = words.clone();
        assert_eq!(invalid_words[index - 2], 2); // The sparse order-record count.
        invalid_words[index - 2] = u64::MAX;
        assert!(decode(&invalid_words).is_err());
        for records in [
            vec![(0.5, 1)],
            vec![(0.0, 1), (0.0, 2)],
            vec![(1.0, 1), (0.0, 2)],
        ] {
            let mut invalid = checkpoint.clone();
            invalid.accepted.delay_buffers[1].event_orders = records;
            assert!(decode(&invalid.to_words()).unwrap_err().contains("delay 1"));
        }
    }

    #[test]
    fn accepted_runtime_word_payload_round_trips_ieee_bits_and_rejects_trailing_data() {
        let checkpoint = checkpoint_with_slew_entries();
        let words = checkpoint.to_words();
        let decoded = VerilogADeviceCheckpoint::from_words(
            checkpoint.instance_name.clone(),
            checkpoint.model_name.clone(),
            checkpoint.source_digest.clone(),
            checkpoint.shape_identity.clone(),
            &words,
        )
        .expect("canonical accepted payload decodes");
        assert_eq!(decoded, checkpoint);
        assert!(!decoded.accepted.slew_filters[0].initialized);
        assert!(decoded.accepted.slew_filters[1].initialized);
        assert_eq!(decoded.accepted.slew_filters[1].next_corner_time, Some(4.0));
        assert_eq!(decoded.accepted.transition_filters[0].pending.len(), 2);
        assert_eq!(
            decoded.accepted.delay_buffers[1].configuration,
            Some(DelayConfiguration::Fixed { delay: 0.25 })
        );
        assert_eq!(
            decoded.accepted.delay_buffers[2].configuration,
            Some(DelayConfiguration::Bounded { max_delay: 2.0 })
        );
        assert_eq!(
            decoded.accepted.transition_filters[0].active,
            checkpoint.accepted.transition_filters[0].active
        );
        assert_eq!(
            decoded.accepted.laplace_filters, checkpoint.accepted.laplace_filters,
            "all accepted Laplace integration lanes must round-trip exactly"
        );

        let mut trailing = words;
        trailing.push(0);
        assert!(
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name,
                checkpoint.model_name,
                checkpoint.source_digest,
                checkpoint.shape_identity,
                &trailing,
            )
            .expect_err("trailing words must fail closed")
            .contains("trailing words")
        );
    }

    #[test]
    fn current_runtime_word_payload_rejects_invalid_absdelay_configuration() {
        let checkpoint = checkpoint_with_slew_entries();
        let words = checkpoint.to_words();
        let delay_section = words
            .windows(6)
            .position(|window| window == [3, 0, 0, 0, 0, 1])
            .expect("delay section contains None followed by Fixed configuration");

        let mut invalid_tag = words.clone();
        invalid_tag[delay_section + 1] = 3;
        assert!(
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name.clone(),
                checkpoint.model_name.clone(),
                checkpoint.source_digest.clone(),
                checkpoint.shape_identity.clone(),
                &invalid_tag,
            )
            .expect_err("unknown delay configuration tags must fail closed")
            .contains("delay 0 configuration tag 3 is invalid")
        );

        let mut invalid_value = checkpoint.clone();
        invalid_value.accepted.delay_buffers[1].configuration =
            Some(DelayConfiguration::Fixed { delay: 0.0 });
        assert!(
            VerilogADeviceCheckpoint::from_words(
                invalid_value.instance_name.clone(),
                invalid_value.model_name.clone(),
                invalid_value.source_digest.clone(),
                invalid_value.shape_identity.clone(),
                &invalid_value.to_words(),
            )
            .expect_err("non-positive delay configurations must fail closed")
            .contains("configuration is not finite and positive")
        );

        let mut missing_configuration = checkpoint;
        missing_configuration.accepted.delay_buffers[1].configuration = None;
        assert!(
            VerilogADeviceCheckpoint::from_words(
                missing_configuration.instance_name.clone(),
                missing_configuration.model_name.clone(),
                missing_configuration.source_digest.clone(),
                missing_configuration.shape_identity.clone(),
                &missing_configuration.to_words(),
            )
            .expect_err("accepted samples without configuration must fail closed")
            .contains("unconfigured delay checkpoint contains accepted samples")
        );
    }

    #[test]
    fn current_runtime_word_payload_rejects_malformed_slew_boolean_and_truncation() {
        let checkpoint = checkpoint_with_slew_entries();
        let words = checkpoint.to_words();

        let first_slew_initialized = words
            .windows(7)
            .position(|window| {
                window
                    == [
                        2,
                        (-0.0_f64).to_bits(),
                        0.0_f64.to_bits(),
                        0.5_f64.to_bits(),
                        1.25_f64.to_bits(),
                        0,
                        u64::from(false),
                    ]
            })
            .expect("first slew entry has a unique serialized prefix")
            + 6;
        let mut malformed = words.clone();
        malformed[first_slew_initialized] = 2;
        assert!(
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name.clone(),
                checkpoint.model_name.clone(),
                checkpoint.source_digest.clone(),
                checkpoint.shape_identity.clone(),
                &malformed,
            )
            .expect_err("non-boolean slew initialization tag must fail closed")
            .contains("slew 0 initialized boolean tag 2 is invalid")
        );

        let slew_count = first_slew_initialized - 6;
        assert!(
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name,
                checkpoint.model_name,
                checkpoint.source_digest,
                checkpoint.shape_identity,
                &words[..slew_count + 4],
            )
            .expect_err("truncated slew entry must fail closed")
            .contains("slew filters declares 2 entries")
        );
    }

    #[test]
    fn circular_origin_payload_round_trips_and_rejects_malformed_history() {
        use rspice_veriloga_runtime::arithmetic::IdtModOrigin;
        let mut checkpoint = checkpoint_with_slew_entries();
        let origin = IdtModOrigin::ZERO
            .rebased(1.0e300, -0.25)
            .unwrap()
            .checkpoint();
        checkpoint.accepted.idtmod_origins = vec![(0, origin)];
        let decode = |checkpoint: &VerilogADeviceCheckpoint| {
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name.clone(),
                checkpoint.model_name.clone(),
                checkpoint.source_digest.clone(),
                checkpoint.shape_identity.clone(),
                &checkpoint.to_words(),
            )
        };
        assert_eq!(decode(&checkpoint).unwrap(), checkpoint);
        for invalid in 0..5 {
            let mut malformed = checkpoint.clone();
            match invalid {
                0 => malformed.accepted.idtmod_origins[0].0 = 1,
                1 => malformed
                    .accepted
                    .idtmod_origins
                    .push(malformed.accepted.idtmod_origins[0].clone()),
                2 => malformed.accepted.idtmod_origins[0].1.exponent = i32::MAX,
                3 => malformed.accepted.idtmod_origins[0].1.words[0] &= !1,
                _ => malformed.accepted.idtmod_origins[0].1.words = vec![1; 65],
            }
            assert!(
                decode(&malformed).is_err(),
                "malformed origin case {invalid}"
            );
        }
        checkpoint.state_version = 10;
        assert!(
            decode(&checkpoint)
                .unwrap_err()
                .contains("unsupported runtime Verilog-A state version 10")
        );
    }

    #[test]
    fn current_runtime_word_payload_rejects_inconsistent_laplace_history_lanes() {
        let mut checkpoint = checkpoint_with_slew_entries();
        checkpoint.accepted.laplace_filters[0].older_state.pop();
        assert!(
            VerilogADeviceCheckpoint::from_words(
                checkpoint.instance_name.clone(),
                checkpoint.model_name.clone(),
                checkpoint.source_digest.clone(),
                checkpoint.shape_identity.clone(),
                &checkpoint.to_words(),
            )
            .expect_err("mismatched Laplace integration lanes must fail closed")
            .contains("history lengths are 2/1/2")
        );
    }
}

#[cfg(feature = "native")]
struct NativeEntryDependencies<'a> {
    current_pairs: &'a [usize],
    prior_currents: &'a [usize],
    branch_unknowns: &'a [usize],
}

/// Invalid instance parameter value reported before it can enter a model.
#[derive(Debug, Clone, PartialEq)]
pub enum ParameterValueError {
    ArrayRequiresSpecialization {
        parameter: SmolStr,
    },
    RequiresGivenElaboration {
        parameter: SmolStr,
        given: bool,
    },
    RequiresElaboration {
        parameter: SmolStr,
        value: f64,
    },
    NonFinite {
        parameter: SmolStr,
        value: f64,
    },
    NonInteger {
        parameter: SmolStr,
        value: f64,
    },
    OutOfRange {
        parameter: SmolStr,
        value: f64,
        constraint: String,
    },
    Excluded {
        parameter: SmolStr,
        value: f64,
    },
    InvalidConstraint {
        parameter: SmolStr,
        detail: String,
    },
}

impl std::fmt::Display for ParameterValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ArrayRequiresSpecialization { parameter } => write!(
                f,
                "parameter '{parameter}' is an array; assign a complete array through source specialization"
            ),
            Self::RequiresGivenElaboration { parameter, given } => write!(
                f,
                "parameter '{parameter}' supplied state {given} changes an elaboration dependency; specialize the source before updating the compiled device"
            ),
            Self::RequiresElaboration { parameter, value } => write!(
                f,
                "parameter '{parameter}' value {value} changes an elaboration dependency; specialize the source before updating the compiled device"
            ),
            Self::NonFinite { parameter, value } => {
                write!(
                    f,
                    "parameter '{parameter}' requires a finite value, got {value}"
                )
            }
            Self::NonInteger { parameter, value } => {
                write!(
                    f,
                    "integer parameter '{parameter}' requires a value representable as a 32-bit signed integer, got {value}"
                )
            }
            Self::OutOfRange {
                parameter,
                value,
                constraint,
            } => write!(
                f,
                "parameter '{parameter}' value {value} violates range {constraint}"
            ),
            Self::Excluded { parameter, value } => write!(
                f,
                "parameter '{parameter}' value {value} is explicitly excluded"
            ),
            Self::InvalidConstraint { parameter, detail } => {
                write!(
                    f,
                    "parameter '{parameter}' has invalid range metadata: {detail}"
                )
            }
        }
    }
}

impl std::error::Error for ParameterValueError {}

/// Browser-side entry-table cache, keyed on the same content identity as the
/// native cache, and shared by every device and by the host qualifying a run
/// ([`crate::wasm_jit::cached_browser_model`]), so a model is emitted once per
/// worker session whoever asks first.
///
/// The entries here are export-name tables and module bytes: the compiled
/// modules themselves live in the worker's own bounded registry, and this
/// cache holds as many models as that registry does
/// ([`crate::wasm_jit::BROWSER_MODEL_CACHE_MODELS`]) so the two tiers cannot
/// disagree about how many are resident. A refusal is kept too, so a model
/// that cannot run in the browser is not emitted again to be refused again.
#[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
pub(crate) fn cached_browser_model(
    model: &std::sync::Arc<CompiledModel>,
    artifact: &CanonicalIrArtifact,
) -> Result<
    (
        std::sync::Arc<WasmJitExecutable>,
        std::sync::Arc<crate::wasm_jit::WasmJitModelArtifact>,
    ),
    String,
> {
    use std::cell::RefCell;
    use std::sync::Arc;

    // The model artifact stays beside its executable: a host collecting the
    // models a build asks for takes the artifact either way.
    type Compiled = (
        Arc<WasmJitExecutable>,
        Arc<crate::wasm_jit::WasmJitModelArtifact>,
    );
    type CacheEntry = (WasmCompileCacheKey, Result<Compiled, String>);
    thread_local! {
        /// Most-recently-used first.
        static WASM_CACHE: RefCell<Vec<CacheEntry>> = const { RefCell::new(Vec::new()) };
    }

    let cache_key = WasmCompileCacheKey {
        mir_digest: artifact.mir_digest.clone(),
        source_digest: model.source_digest.clone(),
        module: model.name.clone(),
        layout: compiled_model_layout_identity(model),
    };
    WASM_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(index) = cache.iter().position(|(key, _)| *key == cache_key) {
            let entry = cache.remove(index);
            let compiled = entry.1.clone();
            cache.insert(0, entry);
            return compiled;
        }

        let compiled = crate::wasm_jit::compile_model_value_module(model, artifact)
            .and_then(|module| {
                let executable = WasmJitExecutable::from_artifact(model, &module)?;
                Ok((Arc::new(executable), Arc::new(module)))
            })
            .map_err(|error| error.to_string());
        cache.insert(0, (cache_key, compiled.clone()));
        cache.truncate(crate::wasm_jit::BROWSER_MODEL_CACHE_MODELS);
        compiled
    })
}

/// Content identity of one browser-side compilation, matching
/// [`NativeCompileCacheKey`]'s canonical lane.
#[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
#[derive(Clone, PartialEq, Eq)]
struct WasmCompileCacheKey {
    mir_digest: SmolStr,
    source_digest: SmolStr,
    module: SmolStr,
    layout: CompiledModelLayoutIdentity,
}

/// Module names of the compilations that actually reached the backend, so
/// tests can assert a cache hit rather than infer one from wall-clock time.
///
/// Recorded per model rather than as one counter: the test binary compiles
/// models on several threads at once, so a single count sampled across a
/// window observes whatever other tests happened to compile meanwhile.
#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
static NATIVE_COMPILE_LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// How many times `module` reached the backend.
#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
pub(crate) fn native_compile_count(module: &str) -> usize {
    NATIVE_COMPILE_LOG
        .lock()
        .expect("native compile log")
        .iter()
        .filter(|name| name.as_str() == module)
        .count()
}

/// The instance and label of each noise source that has reported a negative
/// power. Every copy of an instance shares the set, so a run warns once per
/// source however many frequencies and copies evaluate it.
#[derive(Debug, Clone, Default)]
struct NegativeNoiseReports(
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<(String, String)>>>,
);

impl NegativeNoiseReports {
    /// The warning for `label`'s negative `power` the first time `instance`
    /// reports that label, and `None` every later time.
    fn first(&self, instance: &str, label: String, power: f64) -> Option<String> {
        let mut reported = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let warning = format!(
            "Verilog-A device '{instance}': noise source '{label}' has a negative power \
             ({power:e}) at the operating point and contributes no noise"
        );
        reported
            .insert((instance.to_owned(), label))
            .then_some(warning)
    }
}

pub(crate) fn pure_parameter_arity(op: &Instruction) -> Option<usize> {
    Some(match op {
        Instruction::PushConst(_) | Instruction::PushParam(_) | Instruction::PushParamGiven(_) => 0,
        Instruction::Neg
        | Instruction::Abs
        | Instruction::Sqrt
        | Instruction::Exp
        | Instruction::Log
        | Instruction::Log10
        | Instruction::Sin
        | Instruction::Cos
        | Instruction::Tan
        | Instruction::Sinh
        | Instruction::Cosh
        | Instruction::Tanh
        | Instruction::Asin
        | Instruction::Acos
        | Instruction::Atan
        | Instruction::Asinh
        | Instruction::Acosh
        | Instruction::Atanh
        | Instruction::ExpM1
        | Instruction::Ln1p
        | Instruction::Floor
        | Instruction::Ceil
        | Instruction::Not => 1,
        Instruction::Add
        | Instruction::Sub
        | Instruction::Mul
        | Instruction::Div
        | Instruction::Pow
        | Instruction::Mod
        | Instruction::RemainderQuotient
        | Instruction::ExpTail
        | Instruction::Min
        | Instruction::Max
        | Instruction::Atan2
        | Instruction::Hypot
        | Instruction::FnPow
        | Instruction::Gt
        | Instruction::Lt
        | Instruction::Ge
        | Instruction::Le
        | Instruction::Eq
        | Instruction::Ne
        | Instruction::And
        | Instruction::Or => 2,
        Instruction::IfElse => 3,
        _ => return None,
    })
}

/// Recover operands in push order, retaining the original control flow so
/// that the setup entry only evaluates the selected arm. `merges` counts
/// the implicit selects at each PC of a structured program.
fn trailing_operands<'m, const N: usize>(
    before: &'m [Instruction],
    merges: &[usize],
    leaf: impl Fn(&Instruction) -> bool,
) -> Option<[&'m [Instruction]; N]> {
    let mut end = before.len();
    let mut operands = [&before[..0]; N];
    for operand in operands.iter_mut().rev() {
        let mut needed = 1usize;
        let mut start = end;
        while needed > 0 {
            // Each select replaces one result with a test and two arms.
            needed += 2 * merges.get(start).copied().unwrap_or(0);
            start = start.checked_sub(1)?;
            if matches!(
                before[start],
                Instruction::JumpIfFalse(_) | Instruction::Jump(_)
            ) {
                continue;
            }
            let pops = pure_parameter_arity(&before[start])
                .or_else(|| leaf(&before[start]).then_some(0))?;
            needed = needed - 1 + pops;
        }
        *operand = &before[start..end];
        end = start;
    }
    Some(operands)
}

/// Batches of (analog input slot, sampled value) pairs, one batch for
/// each digital Active region that triggered this instance's event controls.
/// The host and isolated analog event image share the immutable batches.
#[doc(hidden)]
pub type DigitalEventRounds = std::sync::Arc<Vec<Box<[(usize, f64)]>>>;

/// Inputs that parameter defaults, ranges and setup expressions read before
/// the first evaluation. Install them together, since an intermediate context
/// can violate a constraint even when the intended instance is valid.
#[derive(Debug, Clone, Copy)]
pub struct InstanceEnvironment<'a> {
    pub simulation_parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
    /// Absolute temperature in kelvin.
    pub temperature: f64,
    /// The dialect's k/q for `$vt`.
    pub thermal_voltage_per_kelvin: f64,
    pub multiplicity: f64,
    /// Additional terminals with solver nodes but no external connection.
    /// Trailing omitted terminals are already unconnected.
    pub unconnected_terminals: &'a [usize],
}

impl Default for InstanceEnvironment<'_> {
    fn default() -> Self {
        Self {
            simulation_parameters: Default::default(),
            temperature: 300.15,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            multiplicity: 1.0,
            unconnected_terminals: &[],
        }
    }
}

fn validate_instance_environment(context: &VmContext) -> Result<(), VmError> {
    let temperature = context.temperature;
    if !temperature.is_finite() || temperature <= 0.0 {
        return Err(VmError::InvalidRuntimeConfiguration(format!(
            "temperature must be finite and greater than zero kelvin, got {temperature}"
        )));
    }
    let kq = context.thermal_voltage_per_kelvin;
    if !kq.is_finite() || kq <= 0.0 {
        return Err(VmError::InvalidRuntimeConfiguration(format!(
            "k/q must be finite and greater than zero, got {kq}"
        )));
    }
    let m = context.multiplicity;
    if !m.is_finite() || m <= 0.0 {
        return Err(VmError::InvalidRuntimeConfiguration(format!(
            "multiplicity must be finite and greater than zero, got {m}"
        )));
    }
    Ok(())
}

fn disconnect_terminals(context: &mut VmContext, terminals: &[usize]) -> Result<(), VmError> {
    let available = context.port_connected.len();
    for &terminal in terminals {
        let connected = context.port_connected.get_mut(terminal).ok_or_else(|| {
            VmError::InvalidRuntimeConfiguration(format!(
                "unconnected terminal {terminal} is outside the device's {available} terminal(s)"
            ))
        })?;
        *connected = 0;
    }
    Ok(())
}

/// A Verilog-A device instance in a circuit
///
/// Holds the compiled model, runtime context, and circuit connectivity.
#[derive(Debug)]
pub struct VerilogADevice {
    /// Compiler-proven eligibility for externally weighted F/Q integration.
    one_step_dae_split_safe: bool,
    /// A charge needs replay or a shared prelude can overflow a scaled tangent.
    needs_reactive_replay: bool,
    /// Device instance name
    pub name: SmolStr,
    /// Compiled model, shared between clones. Newton line-search snapshots
    /// clone devices per probe; sharing the (potentially megabyte-scale)
    /// program keeps that clone proportional to runtime state only.
    model: std::sync::Arc<CompiledModel>,
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    stamp_prefixes: Option<std::sync::Arc<[vm_prefix::StampPrefixes]>>,
    jacobian_cache: Option<std::sync::Arc<linear::JacobianCache>>,
    /// Runtime execution context
    context: VmContext,
    digital_event_rounds: Option<DigitalEventRounds>,
    /// Mapping from terminal index to circuit node ID (0 = ground)
    node_mapping: std::sync::Arc<Vec<usize>>,
    /// Mapping from internal node index to circuit node ID
    /// When the solver allocates circuit nodes for internal nodes, this maps them
    internal_node_indices: std::sync::Arc<Vec<usize>>,
    /// The module's own declaration name for each internal node, index-aligned
    /// with `internal_node_indices`.
    ///
    /// The compiled bytecode keeps only a count, because nothing it executes
    /// needs a name; the names live in the canonical artifact the same
    /// compilation produced. A host installs them here so an operating point
    /// can publish an internal node under the name the module declares rather
    /// than a positional `__int1` no user can type. The list belongs to the
    /// module rather than to the instance, and a Newton line search clones a
    /// device per candidate point, so it is shared between clones.
    ///
    /// Empty when the host installed none; every reader falls back to the
    /// positional spelling then.
    internal_node_names: std::sync::Arc<[SmolStr]>,
    /// Number of internal nodes in this device
    num_internal_nodes: usize,
    /// Mapping from branch-current unknown ordinal to circuit node ID
    /// (the engine allocates one extra system unknown per potential
    /// contribution branch)
    branch_current_indices: std::sync::Arc<Vec<usize>>,
    /// Per stamp program: instance-static activation (parameter-only
    /// guards evaluated after parameter resolution)
    program_active: Shared<Vec<bool>>,
    /// Per branch unknown: whether any potential contribution drives it
    /// (an undriven branch is forced to zero current)
    branch_active: Shared<Vec<bool>>,
    /// Parameter-resolved tolerances; zero slots for direct branch equations.
    branch_equation_abstols: std::sync::Arc<Vec<f64>>,
    /// Sparse control state in the order of the model's explicit bounds.
    integration_controls: Vec<IntegrationControl>,
    /// Pre-computed matrix indices for O(1) stamping
    matrix_indices: std::sync::Arc<MatrixIndices>,
    /// Byte-addressable mirror of `program_active` for the fused drivers,
    /// which read activation out of a raw array rather than a packed
    /// `Vec<bool>`.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fused_program_active: Shared<Vec<u8>>,
    /// Where each grouped-noise process's metadata is read from (and, in a
    /// build without a JIT backend, the canonical function that evaluates
    /// it), or the reason no plan could be built.
    canonical_noise_plan: CanonicalNoisePlan,
    /// The mode a noise measurement evaluates the module in:
    /// [`SmallSignal`](crate::vm::VerilogAEvaluationMode::SmallSignal), or
    /// [`StaticDaeProbe`](crate::vm::VerilogAEvaluationMode::StaticDaeProbe)
    /// on a copy [`Self::try_prepare_accepted_noise_probe`] set up.
    noise_mode: crate::vm::VerilogAEvaluationMode,
    /// Noise sources this instance has reported a negative power for.
    negative_noise_reports: NegativeNoiseReports,
    /// What the model alone determines, shared by its instances.
    facts: std::sync::Arc<model_facts::ModelFacts>,
    delay_inputs: Option<std::sync::Arc<[delay::Input]>>,
    /// Native compiled model. In native mode this is required: construction
    /// fails if a complete native image cannot be produced.
    #[cfg(feature = "native")]
    native_model: std::sync::Arc<NativeModel>,
    /// The canonical artifact, kept only so the frame oracle can observe a
    /// CFG image's variables as a reader would.
    #[cfg(feature = "frame-oracle")]
    frame_oracle_artifact: Option<std::sync::Arc<CanonicalIrArtifact>>,
    /// Dense semantic export table for the worker-installed secondary module.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    wasm_jit_model: std::sync::Arc<WasmJitExecutable>,
    /// $discontinuity level at the last accepted timestep (edge detector)
    prev_discontinuity: bool,
    /// Integration-state slots that hold a `ddt` operand, ascending and
    /// unique. A module's `ddt` inputs are its charges and fluxes whatever it
    /// calls them, so this is the whole of what a charge-truncation walk has
    /// to look at, and it is fixed by the compiled program: resolving it once
    /// here keeps the walk off the instruction stream.
    dynamic_charge_slots: std::sync::Arc<Vec<usize>>,
    /// `Q` three accepted points back, one entry per
    /// [`Self::dynamic_charge_slots`] entry.
    ///
    /// An order-two truncation estimate differences four accepted charges, and
    /// the accepted record retains two. The fourth point exists only in the
    /// instant before [`Self::apply_validated_advance_state`] promotes older
    /// to previous and drops what older held, so it is taken there.
    dynamic_charge_third_back: Vec<f64>,
    /// Pre-rotation image of each charge slot, kept across steps so an
    /// acceptance allocates nothing.
    dynamic_charge_rotation_scratch: Vec<DynamicChargeRotation>,
    /// Most recent and preceding uninterrupted trapezoidal step widths.
    ddt_intervals: [f64; 2],
}

/// Field by field, so that [`Clone::clone_from`] reuses every buffer the
/// destination already holds (see the same impl on [`VmContext`]): the engine
/// refreshes its rollback copy of every instance once per transient step.
impl Clone for VerilogADevice {
    #[allow(clippy::clone_on_copy)]
    fn clone(&self) -> Self {
        let Self {
            one_step_dae_split_safe,
            needs_reactive_replay,
            name,
            model,
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            stamp_prefixes,
            jacobian_cache,
            context,
            digital_event_rounds,
            node_mapping,
            internal_node_indices,
            internal_node_names,
            num_internal_nodes,
            branch_current_indices,
            program_active,
            branch_active,
            branch_equation_abstols,
            integration_controls,
            matrix_indices,
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            fused_program_active,
            canonical_noise_plan,
            noise_mode,
            negative_noise_reports,
            facts,
            delay_inputs,
            #[cfg(feature = "native")]
            native_model,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm_jit_model,
            prev_discontinuity,
            dynamic_charge_slots,
            dynamic_charge_third_back,
            dynamic_charge_rotation_scratch,
            ddt_intervals,
            #[cfg(feature = "frame-oracle")]
            frame_oracle_artifact,
        } = self;
        Self {
            one_step_dae_split_safe: one_step_dae_split_safe.clone(),
            needs_reactive_replay: *needs_reactive_replay,
            name: name.clone(),
            model: model.clone(),
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            stamp_prefixes: stamp_prefixes.clone(),
            jacobian_cache: jacobian_cache.clone(),
            context: context.clone(),
            digital_event_rounds: digital_event_rounds.clone(),
            node_mapping: node_mapping.clone(),
            internal_node_indices: internal_node_indices.clone(),
            internal_node_names: internal_node_names.clone(),
            num_internal_nodes: num_internal_nodes.clone(),
            branch_current_indices: branch_current_indices.clone(),
            program_active: program_active.clone(),
            branch_active: branch_active.clone(),
            branch_equation_abstols: branch_equation_abstols.clone(),
            integration_controls: integration_controls.clone(),
            matrix_indices: matrix_indices.clone(),
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            fused_program_active: fused_program_active.clone(),
            canonical_noise_plan: canonical_noise_plan.clone(),
            noise_mode: *noise_mode,
            negative_noise_reports: negative_noise_reports.clone(),
            facts: facts.clone(),
            delay_inputs: delay_inputs.clone(),
            #[cfg(feature = "native")]
            native_model: native_model.clone(),
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm_jit_model: wasm_jit_model.clone(),
            prev_discontinuity: prev_discontinuity.clone(),
            dynamic_charge_slots: dynamic_charge_slots.clone(),
            dynamic_charge_third_back: dynamic_charge_third_back.clone(),
            dynamic_charge_rotation_scratch: dynamic_charge_rotation_scratch.clone(),
            ddt_intervals: *ddt_intervals,
            #[cfg(feature = "frame-oracle")]
            frame_oracle_artifact: frame_oracle_artifact.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            one_step_dae_split_safe,
            needs_reactive_replay,
            name,
            model,
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            stamp_prefixes,
            jacobian_cache,
            context,
            digital_event_rounds,
            node_mapping,
            internal_node_indices,
            internal_node_names,
            num_internal_nodes,
            branch_current_indices,
            program_active,
            branch_active,
            branch_equation_abstols,
            integration_controls,
            matrix_indices,
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            fused_program_active,
            canonical_noise_plan,
            noise_mode,
            negative_noise_reports,
            facts,
            delay_inputs,
            #[cfg(feature = "native")]
            native_model,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm_jit_model,
            prev_discontinuity,
            dynamic_charge_slots,
            dynamic_charge_third_back,
            dynamic_charge_rotation_scratch,
            ddt_intervals,
            #[cfg(feature = "frame-oracle")]
            frame_oracle_artifact,
        } = source;
        self.one_step_dae_split_safe
            .clone_from(one_step_dae_split_safe);
        self.needs_reactive_replay = *needs_reactive_replay;
        self.name.clone_from(name);
        share(&mut self.model, model);
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        self.stamp_prefixes.clone_from(stamp_prefixes);
        self.jacobian_cache.clone_from(jacobian_cache);
        self.context.clone_from(context);
        self.digital_event_rounds.clone_from(digital_event_rounds);
        share(&mut self.node_mapping, node_mapping);
        share(&mut self.internal_node_indices, internal_node_indices);
        share(&mut self.internal_node_names, internal_node_names);
        self.num_internal_nodes.clone_from(num_internal_nodes);
        share(&mut self.branch_current_indices, branch_current_indices);
        self.program_active.clone_from(program_active);
        self.branch_active.clone_from(branch_active);
        share(&mut self.branch_equation_abstols, branch_equation_abstols);
        self.integration_controls.clone_from(integration_controls);
        share(&mut self.matrix_indices, matrix_indices);
        #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
        self.fused_program_active.clone_from(fused_program_active);
        self.canonical_noise_plan.clone_from(canonical_noise_plan);
        self.noise_mode = *noise_mode;
        share(
            &mut self.negative_noise_reports.0,
            &negative_noise_reports.0,
        );
        share(&mut self.facts, facts);
        self.delay_inputs.clone_from(delay_inputs);
        #[cfg(feature = "native")]
        share(&mut self.native_model, native_model);
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        share(&mut self.wasm_jit_model, wasm_jit_model);
        self.prev_discontinuity.clone_from(prev_discontinuity);
        share(&mut self.dynamic_charge_slots, dynamic_charge_slots);
        self.dynamic_charge_third_back
            .clone_from(dynamic_charge_third_back);
        self.dynamic_charge_rotation_scratch
            .clone_from(dynamic_charge_rotation_scratch);
        self.ddt_intervals = *ddt_intervals;
        #[cfg(feature = "frame-oracle")]
        self.frame_oracle_artifact.clone_from(frame_oracle_artifact);
    }
}

/// The accepted-state payload's own version, independent of the outer
/// checkpoint file format.
/// Version 20 records histories produced by ordered mixed Active rounds.
/// Older images can have identical shapes and different accepted samples.
/// Version 21 changes parameter, derivative and mixed-event evaluation.
/// Version 22 rejects premature transition corners, slew limits and Zi
/// samples. Version 23 keeps interrupted transition slopes. Older images
/// remain readable for devices without the respective filters.
/// Version 24 preserves local integration error samples. A previous image
/// is compatible only if the device has no explicit integration controls.
pub const RUNTIME_CHECKPOINT_STATE_VERSION: u32 = 24;

/// What one charge slot held immediately before an accepted-state rotation.
///
/// Captured rather than re-derived because the rotation consumes exactly the
/// values the third-back lane needs: it overwrites the older charge and
/// promotes the candidate status in the same pass.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct DynamicChargeRotation {
    /// The older accepted charge, which the rotation is about to overwrite.
    older: f64,
    /// The candidate status, which the rotation advances only for a slot that
    /// published a candidate.
    status: u8,
    /// Whether the slot already carried accepted history.
    initialized: bool,
    /// Consecutive alternating defects on a smooth sequence of charges.
    alternations: u8,
    /// Whether the run of alternations is established at the last accepted
    /// step.
    rings: bool,
    /// Whether an established run is passed over.
    ignored: bool,
}

/// The history used to estimate the error of one dynamic Laplace output.
#[derive(Debug, Clone, Copy)]
pub enum LaplaceControlSlot {
    /// Local state-space filter.
    Filter(usize),
    /// Solver-integrated dynamic output and its explicit absolute tolerance.
    Coupled { index: usize, abstol: f64 },
}

/// One `ddt` operand's charge at a probed solution, with the accepted history
/// a charge-truncation walk differences it against.
///
/// The roles are the ones the native device families hand that walk, so a
/// consumer needs to know nothing about Verilog-A to use it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RuntimeDynamicCharge {
    /// `Q` at the probed solution.
    pub current: f64,
    /// `Q` at the last accepted timepoint.
    pub previous: f64,
    /// `Q` one accepted timepoint before that.
    pub older: f64,
    /// `Q` one accepted timepoint before that again.
    pub third_back: f64,
    /// The accepted companion current `dQ/dt` the site last published.
    pub companion_previous: f64,
    /// Its place among the instance's charges
    /// ([`VerilogADevice::dynamic_charge_count`]).
    pub index: usize,
    /// The companion current of the latest evaluation.
    pub companion: f64,
    /// Whether it integrates by Gear's rule while the circuit takes the
    /// trapezoid ([`VerilogADevice::put_ddt_on_gear`]).
    pub on_gear: bool,
}

/// What one evaluation gave the quantities a step's error is estimated from:
/// each `ddt` operand's charge, and the states of each Laplace filter whose
/// output has a tolerance of its own.
///
/// A plain instance holds these until its next evaluation. A mixed module's
/// trial withdraws them when it is put back
/// ([`VerilogADevice::restore_evaluation_state`]), so its host keeps them here
/// for the estimate that follows ([`VerilogADevice::keep_solved_step`]).
#[derive(Clone, Default)]
pub struct SolvedStep {
    /// The tightest explicit operator bound before withdrawing this trial.
    integration_limit: Option<rspice_veriloga_runtime::IntegrationBound>,
    /// One entry per charge slot.
    charges: Vec<SolvedCharge>,
    /// Integrals evaluated by the mixed host, on a common branch for idtmod.
    integrals: Vec<crate::laplace::LaplaceOutputState>,
    /// One entry per Laplace filter, empty where nothing is estimated.
    filters: Vec<Vec<crate::laplace::LaplaceOutputState>>,
    /// The rules of the `ddt` operands and of the filters.
    ddt_rule: crate::vm::IntegrationCoefficients,
    state_rule: crate::vm::IntegrationCoefficients,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct IntegrationControl {
    abstol: f64,
    reset: Option<usize>,
    history: rspice_veriloga_runtime::IntegrationHistory,
}

impl IntegrationControl {
    fn sample(
        &self,
        ctx: &VmContext,
        slot: usize,
        kind: crate::canonical_ir::CanonicalStateOperator,
    ) -> Option<rspice_veriloga_runtime::IntegrationSample> {
        use rspice_veriloga_runtime::IntegrationSample;
        if !ctx.state_initialized[slot]
            || ctx.state_candidate_valid[slot] != crate::vm::INTEGRATION_CANDIDATE_VALID
        {
            return None;
        }
        if kind == crate::canonical_ir::CanonicalStateOperator::Ddt {
            return Some(IntegrationSample::Derivative([
                ctx.state_values[slot],
                ctx.state_values_prev[slot],
                ctx.state_values_older[slot],
            ]));
        }
        let inputs = [
            ctx.state_derivatives[slot],
            ctx.state_derivatives_prev[slot],
        ];
        match self.reset {
            Some(reset) if ctx.variables[reset] != 0.0 => None,
            Some(_) => Some(IntegrationSample::Resettable(inputs)),
            None => Some(IntegrationSample::Integral(inputs)),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SolvedCharge {
    charge: f64,
    rate: f64,
    /// Whether the evaluation reached the operator.
    evaluated: bool,
}

/// Reusable, ephemeral image of evaluated scalar variables and reporting state.
/// The mixed host restores solver/discrete inputs separately. Accepted operator
/// histories stay in the device; this is not a persistent checkpoint. Limiter
/// iteration history retains its existing solver-owned Newton lifetime.
#[derive(Clone, Default)]
pub struct VerilogAEvaluationSnapshot {
    model: Option<std::sync::Arc<CompiledModel>>,
    variables: crate::vm::Variables,
    timer_event_bound: f64,
    limiter_active: u8,
}

/// Versioned accepted runtime state for one compiled Verilog-A instance.
/// Compiled programs, topology, and solver caches are intentionally absent.
#[derive(Debug, Clone, PartialEq)]
pub struct VerilogADeviceCheckpoint {
    pub instance_name: SmolStr,
    pub model_name: SmolStr,
    pub source_digest: SmolStr,
    pub shape_identity: SmolStr,
    pub state_version: u32,
    pub ddt_history: DdtHistory,
    pub integration_history: Vec<rspice_veriloga_runtime::IntegrationHistory>,
    pub accepted: VmAcceptedCheckpoint,
    pub prev_discontinuity: bool,
}

impl VerilogADeviceCheckpoint {
    /// Exact, endian-independent word representation used by the outer
    /// portable checkpoint format. Floating-point values are stored by IEEE
    /// bits, preserving signed zero and every accepted finite value exactly.
    pub fn to_words(&self) -> Vec<u64> {
        let mut encoder = CheckpointWordEncoder::default();
        encoder.word(u64::from(self.state_version));
        encoder.boolean(self.prev_discontinuity);
        encoder.float(self.accepted.time);
        encoder.floats(&self.accepted.variables);
        encoder.floats(&self.accepted.state_values_prev);
        encoder.floats(&self.accepted.state_values_older);
        encoder.floats(&self.accepted.state_derivatives_prev);
        encoder.booleans(&self.accepted.state_initialized);
        encoder.word(self.accepted.delay_buffers.len() as u64);
        for delay in &self.accepted.delay_buffers {
            match delay.configuration {
                None => encoder.word(0),
                Some(crate::vm::DelayConfiguration::Fixed { delay }) => {
                    encoder.word(1);
                    encoder.float(delay);
                }
                Some(crate::vm::DelayConfiguration::Bounded { max_delay }) => {
                    encoder.word(2);
                    encoder.float(max_delay);
                }
            }
            encoder.word(delay.samples.len() as u64);
            for &(time, value) in &delay.samples {
                encoder.float(time);
                encoder.float(value);
            }
            encoder.word(delay.left_limits.len() as u64);
            for &(time, left) in &delay.left_limits {
                encoder.float(time);
                encoder.float(left);
            }
            encoder.word(delay.event_orders.len() as u64);
            for &(time, order) in &delay.event_orders {
                encoder.float(time);
                encoder.word(u64::from(order));
            }
        }
        encoder.word(self.accepted.transition_filters.len() as u64);
        for state in &self.accepted.transition_filters {
            encoder.boolean(state.initialized);
            encoder.float(state.input);
            encoder.float(state.output);
            encoder.float(state.time);
            if let Some(active) = state.active {
                encoder.word(if active.adjustment.is_some() { 2 } else { 1 });
                encoder.float(active.origin_time);
                encoder.float(active.origin_value);
                encoder.float(active.destination);
                encoder.float(active.end_time);
                if let Some(slope) = active.adjustment {
                    encoder.float(slope.reference);
                    encoder.float(slope.width);
                }
            } else {
                encoder.word(0);
            }
            encoder.word(state.pending.len() as u64);
            for pending in &state.pending {
                encoder.float(pending.start_time);
                encoder.float(pending.destination);
                encoder.float(pending.rise_time);
                encoder.float(pending.fall_time);
            }
        }
        encoder.word(self.accepted.slew_filters.len() as u64);
        for state in &self.accepted.slew_filters {
            encoder.float(state.output);
            encoder.float(state.input);
            encoder.float(state.input_slope);
            encoder.float(state.prev_time);
            encoder.optional_float(state.next_corner_time);
            encoder.boolean(state.initialized);
        }
        encoder.word(self.accepted.cross_detectors.len() as u64);
        for state in &self.accepted.cross_detectors {
            encoder.float(state.value);
            encoder.float(state.time);
            encoder.word(match state.side {
                -1 => 0,
                0 => 1,
                1 => 2,
                _ => u64::MAX,
            });
            encoder.float(state.last_event_time);
            encoder.float(state.last_crossing_time);
            encoder.boolean(state.initialized);
        }
        encoder.word(self.accepted.laplace_filters.len() as u64);
        for state in &self.accepted.laplace_filters {
            encoder.floats(&state.state);
            encoder.floats(&state.older_state);
            encoder.floats(&state.derivative);
        }
        encoder.word(self.accepted.zi_filters.len() as u64);
        for state in &self.accepted.zi_filters {
            encoder.zi(state);
        }
        encoder.optional_float(self.accepted.timer_event_bound);
        encoder.optional_float(self.accepted.accepted_event_step);
        encoder.word(self.accepted.idtmod_origins.len() as u64);
        for (slot, origin) in &self.accepted.idtmod_origins {
            encoder.word(*slot as u64);
            encoder.boolean(origin.negative);
            encoder.word(u64::from(origin.exponent as u32));
            encoder.word(origin.words.len() as u64);
            for &word in &origin.words {
                encoder.word(word);
            }
        }
        encoder.word(self.accepted.analog_system.len() as u64);
        encoder
            .words
            .extend_from_slice(&self.accepted.analog_system);
        encoder.boolean(self.accepted.analog_files.is_some());
        if let Some(image) = &self.accepted.analog_files {
            encoder.text(image);
        }
        self.ddt_history.encode(&mut encoder);
        encoder.word(self.integration_history.len() as u64);
        for history in &self.integration_history {
            encoder.float(history.previous_dt);
            encoder.float(history.older_dt);
            encoder.float(history.sample);
        }
        encoder.words
    }

    pub fn from_words(
        instance_name: SmolStr,
        model_name: SmolStr,
        source_digest: SmolStr,
        shape_identity: SmolStr,
        words: &[u64],
    ) -> Result<Self, String> {
        use crate::laplace::LaplaceCheckpoint;
        use crate::vm::{
            CrossCheckpoint, DelayBuffer, DelayCheckpoint, DelayConfiguration,
            PendingTransitionCheckpoint, SlewCheckpoint, TransitionCheckpoint,
            TransitionSegmentCheckpoint,
        };

        let mut decoder = CheckpointWordDecoder::new(words);
        let state_version = decoder.u32("state version")?;
        if !matches!(state_version, 21..=RUNTIME_CHECKPOINT_STATE_VERSION) {
            return Err(format!(
                "unsupported runtime Verilog-A state version {state_version}; expected version {RUNTIME_CHECKPOINT_STATE_VERSION}"
            ));
        }
        let prev_discontinuity = decoder.boolean("previous discontinuity")?;
        let time = decoder.float("accepted time")?;
        let variables = decoder.floats("variables")?;
        let state_values_prev = decoder.floats("previous state values")?;
        let state_values_older = decoder.floats("older state values")?;
        let state_derivatives_prev = decoder.floats("previous state derivatives")?;
        let state_initialized = decoder.booleans("state initialization flags")?;

        let delay_count = decoder.length("delay buffers", 1)?;
        let mut delay_buffers = Vec::with_capacity(delay_count);
        for index in 0..delay_count {
            let configuration = match decoder.word(&format!("delay {index} configuration"))? {
                0 => None,
                1 => Some(DelayConfiguration::Fixed {
                    delay: decoder.float(&format!("delay {index} fixed delay"))?,
                }),
                2 => Some(DelayConfiguration::Bounded {
                    max_delay: decoder.float(&format!("delay {index} maximum delay"))?,
                }),
                tag => {
                    return Err(format!("delay {index} configuration tag {tag} is invalid"));
                }
            };
            let count = decoder.length(&format!("delay {index} samples"), 2)?;
            let sample_limit = rspice_veriloga_runtime::transport_delay::MAX_DELAY_HISTORY_SAMPLES;
            if count > sample_limit {
                return Err(format!(
                    "delay {index} exceeds the supported history sample limit"
                ));
            }
            let mut samples = Vec::with_capacity(count);
            for sample in 0..count {
                samples.push((
                    decoder.float(&format!("delay {index} sample {sample} time"))?,
                    decoder.float(&format!("delay {index} sample {sample} value"))?,
                ));
            }
            let left_count = decoder.length(&format!("delay {index} left limits"), 2)?;
            if left_count > sample_limit - count {
                return Err(format!(
                    "delay {index} exceeds the supported history sample limit"
                ));
            }
            let mut left_limits = Vec::with_capacity(left_count);
            for sample in 0..left_count {
                left_limits.push((
                    decoder.float(&format!("delay {index} left limit {sample} time"))?,
                    decoder.float(&format!("delay {index} left limit {sample} value"))?,
                ));
            }
            let order_count = decoder.length(&format!("delay {index} event orders"), 2)?;
            if order_count > left_count || order_count > sample_limit - count - left_count {
                return Err(format!(
                    "delay {index} exceeds the supported event-order history limit"
                ));
            }
            let mut event_orders = Vec::with_capacity(order_count);
            for sample in 0..order_count {
                event_orders.push((
                    decoder.float(&format!("delay {index} event order {sample} time"))?,
                    decoder.u32(&format!("delay {index} event order {sample} bound"))?,
                ));
            }
            let checkpoint = DelayCheckpoint {
                event_orders,
                left_limits,
                configuration,
                samples,
            };
            DelayBuffer::validate_checkpoint(&checkpoint)
                .map_err(|error| format!("delay {index} checkpoint is invalid: {error}"))?;
            delay_buffers.push(checkpoint);
        }

        let transition_count = decoder.length("transition filters", 6)?;
        if state_version < 23 && transition_count != 0 {
            return Err(format!(
                "unsupported runtime Verilog-A state version {state_version} with transition histories, restart from time zero"
            ));
        }
        let mut transition_filters = Vec::with_capacity(transition_count);
        for index in 0..transition_count {
            let initialized = decoder.boolean(&format!("transition {index} initialized"))?;
            let input = decoder.float(&format!("transition {index} input"))?;
            let output = decoder.float(&format!("transition {index} output"))?;
            let time = decoder.float(&format!("transition {index} accepted time"))?;
            let active = match decoder.word(&format!("transition {index} segment"))? {
                0 => None,
                tag @ (1 | 2) => Some(TransitionSegmentCheckpoint {
                    origin_time: decoder
                        .float(&format!("transition {index} active origin time"))?,
                    origin_value: decoder
                        .float(&format!("transition {index} active origin value"))?,
                    destination: decoder
                        .float(&format!("transition {index} active destination"))?,
                    end_time: decoder.float(&format!("transition {index} active end time"))?,
                    adjustment: if tag == 2 {
                        Some(crate::vm::TransitionAdjustment {
                            reference: decoder
                                .float(&format!("transition {index} slope reference"))?,
                            width: decoder.float(&format!("transition {index} slope width"))?,
                        })
                    } else {
                        None
                    },
                }),
                tag => return Err(format!("invalid transition {index} segment tag {tag}")),
            };
            let pending_count = decoder.length(&format!("transition {index} pending"), 4)?;
            let mut pending = Vec::with_capacity(pending_count);
            for pending_index in 0..pending_count {
                pending.push(PendingTransitionCheckpoint {
                    start_time: decoder.float(&format!(
                        "transition {index} pending {pending_index} start time"
                    ))?,
                    destination: decoder.float(&format!(
                        "transition {index} pending {pending_index} destination"
                    ))?,
                    rise_time: decoder.float(&format!(
                        "transition {index} pending {pending_index} rise time"
                    ))?,
                    fall_time: decoder.float(&format!(
                        "transition {index} pending {pending_index} fall time"
                    ))?,
                });
            }
            transition_filters.push(TransitionCheckpoint {
                input,
                output,
                time,
                active,
                pending,
                initialized,
            });
        }

        let slew_count = decoder.length("slew filters", 6)?;
        let mut slew_filters = Vec::with_capacity(slew_count);
        for index in 0..slew_count {
            slew_filters.push(SlewCheckpoint {
                output: decoder.float(&format!("slew {index} output"))?,
                input: decoder.float(&format!("slew {index} input"))?,
                input_slope: decoder.float(&format!("slew {index} input slope"))?,
                prev_time: decoder.float(&format!("slew {index} previous time"))?,
                next_corner_time: decoder
                    .optional_float(&format!("slew {index} catch-up corner"))?,
                initialized: decoder.boolean(&format!("slew {index} initialized"))?,
            });
        }

        let cross_count = decoder.length("cross detectors", 6)?;
        let mut cross_detectors = Vec::with_capacity(cross_count);
        for index in 0..cross_count {
            cross_detectors.push(CrossCheckpoint {
                value: decoder.float(&format!("cross {index} value"))?,
                time: decoder.float(&format!("cross {index} time"))?,
                side: match decoder.word(&format!("cross {index} side"))? {
                    0 => -1,
                    1 => 0,
                    2 => 1,
                    value => return Err(format!("cross {index} side tag {value} is invalid")),
                },
                last_event_time: decoder.float(&format!("cross {index} last event"))?,
                last_crossing_time: decoder.float(&format!("cross {index} last crossing"))?,
                initialized: decoder.boolean(&format!("cross {index} initialized"))?,
            });
        }

        let laplace_count = decoder.length("Laplace filters", 3)?;
        let mut laplace_filters = Vec::with_capacity(laplace_count);
        for index in 0..laplace_count {
            let state = decoder.floats(&format!("Laplace filter {index} state"))?;
            let older_state = decoder.floats(&format!("Laplace filter {index} older state"))?;
            let derivative = decoder.floats(&format!("Laplace filter {index} derivative"))?;
            if older_state.len() != state.len() || derivative.len() != state.len() {
                return Err(format!(
                    "Laplace filter {index} history lengths are {}/{}/{}, expected three equal lanes",
                    state.len(),
                    older_state.len(),
                    derivative.len()
                ));
            }
            if state
                .iter()
                .chain(&older_state)
                .chain(&derivative)
                .any(|value| !value.is_finite())
            {
                return Err(format!(
                    "Laplace filter {index} state contains a non-finite value"
                ));
            }
            laplace_filters.push(LaplaceCheckpoint {
                state,
                older_state,
                derivative,
            });
        }

        let zi_count = decoder.length("Zi filters", 12)?;
        // DC continuation can remap a device's terminals and parameters.
        // Reject obsolete samples here, before its shape can be retargeted.
        if state_version == 21 && (slew_count != 0 || zi_count != 0) {
            return Err(
                "unsupported runtime Verilog-A state version 21 with slew or Zi histories, restart from time zero"
                    .into(),
            );
        }
        let mut zi_filters = Vec::with_capacity(zi_count);
        for index in 0..zi_count {
            zi_filters.push(decoder.zi(index)?);
        }
        let timer_event_bound = decoder.optional_float("timer event bound")?;
        let accepted_event_step = decoder.optional_float("accepted event step")?;
        let mut idtmod_origins = Vec::new();
        let count = decoder.length("idtmod origins", 4)?;
        if count > state_initialized.len() {
            return Err("idtmod origin count exceeds the state count".into());
        }
        for _ in 0..count {
            let slot = usize::try_from(decoder.word("idtmod slot")?)
                .map_err(|_| "idtmod slot exceeds this platform")?;
            let negative = decoder.boolean("idtmod origin sign")?;
            let exponent = decoder.u32("idtmod origin exponent")? as i32;
            let count = decoder.length("idtmod origin words", 1)?;
            if count > rspice_veriloga_runtime::arithmetic::IdtModOrigin::MAX_CHECKPOINT_WORDS {
                return Err("idtmod origin exceeds the exact history capacity".into());
            }
            let mut words = Vec::with_capacity(count);
            for _ in 0..count {
                words.push(decoder.word("idtmod origin word")?);
            }
            let origin = rspice_veriloga_runtime::arithmetic::IdtModOriginCheckpoint {
                negative,
                exponent,
                words,
            };
            rspice_veriloga_runtime::arithmetic::IdtModOrigin::from_checkpoint(&origin)?;
            if slot >= state_initialized.len()
                || idtmod_origins
                    .last()
                    .is_some_and(|(previous, _)| *previous >= slot)
            {
                return Err("idtmod checkpoint slots must be ordered, unique, and in range".into());
            }
            idtmod_origins.push((slot, origin));
        }
        let count = decoder.length("system-function seeds", 1)?;
        let mut analog_system = Vec::with_capacity(count);
        for _ in 0..count {
            analog_system.push(decoder.word("system-function seed word")?);
        }
        let analog_files = if decoder.boolean("open files present")? {
            Some(decoder.text("open files")?)
        } else {
            None
        };
        let ddt_history = DdtHistory::decode(&mut decoder)?;
        let mut integration_history = Vec::new();
        if state_version >= 24 {
            let count = decoder.length("integration histories", 3)?;
            if count > state_initialized.len() {
                return Err("integration history count exceeds the state count".into());
            }
            integration_history.reserve_exact(count);
            for _ in 0..count {
                let history = rspice_veriloga_runtime::IntegrationHistory {
                    previous_dt: decoder.float("integration previous interval")?,
                    older_dt: decoder.float("integration older interval")?,
                    sample: decoder.float("integration sample")?,
                };
                if !history.valid() {
                    return Err("invalid integration history".into());
                }
                integration_history.push(history);
            }
        }
        decoder.finish()?;
        Ok(Self {
            instance_name,
            model_name,
            source_digest,
            shape_identity,
            state_version: RUNTIME_CHECKPOINT_STATE_VERSION,
            ddt_history,
            integration_history,
            accepted: VmAcceptedCheckpoint {
                time,
                variables,
                state_values_prev,
                state_values_older,
                state_derivatives_prev,
                state_initialized,
                idtmod_origins,
                delay_buffers,
                transition_filters,
                slew_filters,
                cross_detectors,
                laplace_filters,
                zi_filters,
                timer_event_bound,
                accepted_event_step,
                analog_system,
                analog_files,
            },
            prev_discontinuity,
        })
    }

    pub fn retained_value_count(&self) -> usize {
        self.to_words().len()
    }
}

#[derive(Default)]
pub(crate) struct CheckpointWordEncoder {
    pub(crate) words: Vec<u64>,
}

impl CheckpointWordEncoder {
    pub(crate) fn word(&mut self, value: u64) {
        self.words.push(value);
    }
    fn boolean(&mut self, value: bool) {
        self.word(u64::from(value));
    }
    pub(crate) fn float(&mut self, value: f64) {
        self.word(value.to_bits());
    }
    pub(crate) fn floats(&mut self, values: &[f64]) {
        self.word(values.len() as u64);
        self.words
            .extend(values.iter().map(|value| value.to_bits()));
    }
    fn booleans(&mut self, values: &[bool]) {
        self.word(values.len() as u64);
        self.words
            .extend(values.iter().map(|value| u64::from(*value)));
    }
    fn optional_float(&mut self, value: Option<f64>) {
        self.boolean(value.is_some());
        if let Some(value) = value {
            self.float(value);
        }
    }
    /// The byte count, then the bytes eight to a word, little-endian.
    fn text(&mut self, text: &str) {
        self.word(text.len() as u64);
        self.words.extend(text.as_bytes().chunks(8).map(|chunk| {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            u64::from_le_bytes(word)
        }));
    }

    pub(crate) fn zi(&mut self, state: &crate::zfilter::ZiCheckpoint) {
        self.boolean(state.definition_frozen);
        self.floats(&state.num);
        self.floats(&state.den);
        self.float(state.period);
        self.float(state.first_transition);
        self.floats(&state.x_hist);
        self.floats(&state.y_hist);
        self.float(state.held);
        self.float(state.ramp_start_time);
        self.float(state.ramp_end_time);
        self.float(state.ramp_start_value);
        self.word(state.next_sample_index);
        self.optional_float(state.accepted_time);
        self.boolean(state.transient_active);
        self.boolean(state.transient_seen);
    }
}

pub(crate) struct CheckpointWordDecoder<'a> {
    words: &'a [u64],
    cursor: usize,
}

impl<'a> CheckpointWordDecoder<'a> {
    pub(crate) fn new(words: &'a [u64]) -> Self {
        Self { words, cursor: 0 }
    }
    fn remaining(&self) -> usize {
        self.words.len().saturating_sub(self.cursor)
    }
    pub(crate) fn word(&mut self, name: &str) -> Result<u64, String> {
        let value = self
            .words
            .get(self.cursor)
            .copied()
            .ok_or_else(|| format!("runtime Verilog-A payload ended before {name}"))?;
        self.cursor += 1;
        Ok(value)
    }
    fn u32(&mut self, name: &str) -> Result<u32, String> {
        u32::try_from(self.word(name)?).map_err(|_| format!("{name} exceeds u32"))
    }
    fn boolean(&mut self, name: &str) -> Result<bool, String> {
        match self.word(name)? {
            0 => Ok(false),
            1 => Ok(true),
            value => Err(format!("{name} boolean tag {value} is invalid")),
        }
    }
    pub(crate) fn float(&mut self, name: &str) -> Result<f64, String> {
        Ok(f64::from_bits(self.word(name)?))
    }
    pub(crate) fn length(&mut self, name: &str, words_per_entry: usize) -> Result<usize, String> {
        let length = usize::try_from(self.word(&format!("{name} count"))?)
            .map_err(|_| format!("{name} count exceeds this platform"))?;
        let required = length
            .checked_mul(words_per_entry)
            .ok_or_else(|| format!("{name} size overflows"))?;
        if required > self.remaining() {
            return Err(format!(
                "{name} declares {length} entries but only {} payload words remain",
                self.remaining()
            ));
        }
        Ok(length)
    }
    pub(crate) fn floats(&mut self, name: &str) -> Result<Vec<f64>, String> {
        let length = self.length(name, 1)?;
        let mut values = Vec::with_capacity(length);
        for index in 0..length {
            values.push(self.float(&format!("{name} value {index}"))?);
        }
        Ok(values)
    }
    fn booleans(&mut self, name: &str) -> Result<Vec<bool>, String> {
        let length = self.length(name, 1)?;
        let mut values = Vec::with_capacity(length);
        for index in 0..length {
            values.push(self.boolean(&format!("{name} value {index}"))?);
        }
        Ok(values)
    }
    fn optional_float(&mut self, name: &str) -> Result<Option<f64>, String> {
        if self.boolean(&format!("{name} present"))? {
            Ok(Some(self.float(name)?))
        } else {
            Ok(None)
        }
    }
    fn text(&mut self, name: &str) -> Result<String, String> {
        let length = usize::try_from(self.word(&format!("{name} length"))?)
            .map_err(|_| format!("{name} length exceeds this platform"))?;
        let words = self.length_words(name, length.div_ceil(8))?;
        let mut bytes = Vec::with_capacity(length);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        if bytes[length..].iter().any(|byte| *byte != 0) {
            return Err(format!("{name} has bytes past its length"));
        }
        bytes.truncate(length);
        String::from_utf8(bytes).map_err(|_| format!("{name} is not UTF-8"))
    }
    /// The next `count` words, when that many remain.
    fn length_words(&mut self, name: &str, count: usize) -> Result<&'a [u64], String> {
        if count > self.remaining() {
            return Err(format!(
                "{name} needs {count} words but only {} payload words remain",
                self.remaining()
            ));
        }
        let words = &self.words[self.cursor..self.cursor + count];
        self.cursor += count;
        Ok(words)
    }
    pub(crate) fn finish(self) -> Result<(), String> {
        if self.cursor == self.words.len() {
            Ok(())
        } else {
            Err(format!(
                "runtime Verilog-A payload has {} trailing words",
                self.words.len() - self.cursor
            ))
        }
    }

    pub(crate) fn zi(&mut self, index: usize) -> Result<crate::zfilter::ZiCheckpoint, String> {
        Ok(crate::zfilter::ZiCheckpoint {
            definition_frozen: self.boolean(&format!("Zi filter {index} frozen"))?,
            num: self.floats(&format!("Zi filter {index} numerator"))?,
            den: self.floats(&format!("Zi filter {index} denominator"))?,
            period: self.float(&format!("Zi filter {index} period"))?,
            first_transition: self.float(&format!("Zi filter {index} first transition"))?,
            x_hist: self.floats(&format!("Zi filter {index} input history"))?,
            y_hist: self.floats(&format!("Zi filter {index} output history"))?,
            held: self.float(&format!("Zi filter {index} held output"))?,
            ramp_start_time: self.float(&format!("Zi filter {index} ramp start time"))?,
            ramp_end_time: self.float(&format!("Zi filter {index} ramp end time"))?,
            ramp_start_value: self.float(&format!("Zi filter {index} ramp start value"))?,
            next_sample_index: self.word(&format!("Zi filter {index} sample index"))?,
            accepted_time: self.optional_float(&format!("Zi filter {index} accepted time"))?,
            transient_active: self.boolean(&format!("Zi filter {index} active"))?,
            transient_seen: self.boolean(&format!("Zi filter {index} seen"))?,
        })
    }
}

/// Pre-computed matrix indices for fast stamping
#[derive(Debug, Clone, Default)]
pub struct MatrixIndices {
    /// Jacobian mappings grouped per stamp program.
    pub jacobian: Vec<Vec<JacobianIndex>>,
    /// Those of `jacobian` a stamp by compiled code visits: all but the ones
    /// that code finds zero whatever the bias. They keep their places in the
    /// matrix, so its structure is the same either way.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    stamped: StampPlan,
    /// Reactive (charge) Jacobian mappings grouped per stamp program.
    pub reactive: Vec<Vec<JacobianIndex>>,
    /// RHS mappings grouped per stamp program.
    pub rhs: Vec<Vec<RhsIndex>>,
    /// `(row, kind slot)` of each shorting switch whose two nodes this
    /// instance binds to one circuit node; see
    /// [`crate::codegen::CompiledShortingSwitch`].
    pub self_shorted_switches: Vec<(usize, usize)>,
}

/// What one stamp works in, the same for every instance a thread stamps: what
/// it holds means nothing once the stamp is over, and a circuit of many
/// instances finds it where the last one left it.
#[derive(Default)]
struct StampScratch {
    // Like the published entries, VM storage can be reused by the next
    // device on this thread. A nested stamp borrows its own scratch.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    operands: Vec<f64>,
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    locals: Vec<f64>,
    /// Every derivative compiled code writes, in model order.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    jacobians: Vec<f64>,
    /// The entries and sources of the stamp, which the solver gets only once
    /// all of them are found to have a value.
    matrix: Vec<(usize, usize, f64)>,
    sources: Vec<(usize, f64)>,
}

thread_local! {
    static STAMP_SCRATCH: std::cell::RefCell<StampScratch> = std::cell::RefCell::default();
}

impl StampScratch {
    /// Run `stamp` in this thread's scratch.
    fn with<T>(stamp: impl FnOnce(&mut Self) -> T) -> T {
        STAMP_SCRATCH.with(|slot| {
            // A solver callback can stamp another device before we are done
            // publishing this one's entries. Give that call private storage.
            let Ok(mut scratch) = slot.try_borrow_mut() else {
                return stamp(&mut Self::default());
            };
            scratch.matrix.clear();
            scratch.sources.clear();
            stamp(&mut scratch)
        })
    }

    /// Hand the stamp to the solver.
    fn publish(
        &self,
        mut matrix_add: impl FnMut(usize, usize, f64),
        mut rhs_add: impl FnMut(usize, f64),
    ) {
        for &(row, col, value) in &self.matrix {
            matrix_add(row, col, value);
        }
        for &(row, value) in &self.sources {
            rhs_add(row, value);
        }
    }
}

/// What a stamp by compiled code adds and where, program after program in the
/// order it visits them, so that a circuit of many instances reads one run of
/// memory of each.
#[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
#[derive(Debug, Clone, Default)]
struct StampPlan {
    programs: Box<[PlannedProgram]>,
    entries: Box<[PlannedEntry]>,
    sources: Box<[(usize, f64)]>,
}

#[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
#[derive(Debug, Clone)]
struct PlannedProgram {
    entries: std::ops::Range<usize>,
    sources: std::ops::Range<usize>,
    /// The terminal pair its contribution is the current of.
    current_pair: Option<(usize, usize)>,
    /// A current, which the multiplicity scales; a potential is not.
    is_current: bool,
    /// Its equation is a row of currents or a constraint, not that of a
    /// potential source.
    is_residual: bool,
}

#[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
#[derive(Debug, Clone)]
struct PlannedEntry {
    /// Its place among the derivatives the compiled code writes.
    value: usize,
    /// The matrix place, `None` where one side is ground.
    place: Option<(usize, usize)>,
    axis: crate::codegen::ColumnAxis,
    sign: f64,
    /// Which derivative of its program it is, to name it.
    jacobian_idx: usize,
}

/// Single Jacobian matrix entry index
#[derive(Debug, Clone)]
pub struct JacobianIndex {
    /// Row in circuit matrix (None = ground)
    pub row: Option<usize>,
    /// Column in circuit matrix (None = ground)
    pub col: Option<usize>,
    /// Index into stamp programs
    pub program_idx: usize,
    /// Index into Jacobian programs
    pub jacobian_idx: usize,
    /// Sign multiplier
    pub sign: f64,
}

/// Single RHS vector entry index
#[derive(Debug, Clone)]
pub struct RhsIndex {
    /// Node in circuit (None = ground)
    pub node: Option<usize>,
    /// Sign multiplier
    pub sign: f64,
    /// Index into stamp programs
    pub program_idx: usize,
}

/// Where one grouped noise process's metadata sits among the metadata
/// outputs, by position.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalNoiseProcessValues {
    process_id: usize,
    active: usize,
    psd: usize,
    exponent: Option<usize>,
    table: Vec<usize>,
}

impl CanonicalNoiseProcessValues {
    /// The layout of `model`'s metadata outputs: each process's activation,
    /// power, exponent when it has one, then its table, in process order.
    ///
    /// A property of the compiled model alone. [`GroupedNoiseMetadata::build`]
    /// places the canonical outputs in this order and refuses a canonical
    /// process whose shape differs from the compiled one, so a compiled
    /// metadata entry publishes exactly these positions.
    fn layout(model: &CompiledModel) -> Vec<Self> {
        let mut next = 0;
        let mut place = || {
            next += 1;
            next - 1
        };
        model
            .noise_sources
            .iter()
            .enumerate()
            .map(|(process_id, source)| Self {
                process_id,
                active: place(),
                psd: place(),
                exponent: source.exponent_program.is_some().then(&mut place),
                table: (0..source
                    .table
                    .as_ref()
                    .map_or(0, |(points, _)| points.len().saturating_mul(2)))
                    .map(|_| place())
                    .collect(),
            })
            .collect()
    }

    /// How many outputs `layout` places.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn output_count(layout: &[Self]) -> usize {
        layout
            .iter()
            .map(|process| 2 + usize::from(process.exponent.is_some()) + process.table.len())
            .sum()
    }
}

/// A grouped-noise instance's plan: where each process's metadata is read
/// from, and, in a build without a JIT backend, the canonical function the
/// interpreter evaluates for it. A JIT build's metadata is an entry of the
/// model's compiled image.
#[derive(Debug, Clone)]
struct CanonicalNoiseRuntimePlan {
    processes: Vec<CanonicalNoiseProcessValues>,
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    evaluator: CanonicalNoiseEvaluator,
}

#[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
#[derive(Debug, Clone)]
struct CanonicalNoiseEvaluator {
    function: crate::canonical_ir::CfgFunction,
    outputs: Vec<crate::canonical_ir::ValueId>,
    /// See [`GroupedNoiseMetadata::sites`].
    sites: Vec<crate::vm::PeriodicOperatorSite>,
    /// See [`GroupedNoiseMetadata::filters`].
    filters: NoiseFilters,
    branch_endpoints: Vec<(Option<usize>, Option<usize>)>,
    used_branch_flows: std::collections::HashSet<usize>,
}

/// The canonical function a module's grouped-noise metadata is computed by,
/// pruned to its outputs: what the interpreter evaluates, and what the JIT
/// backends compile.
pub(crate) struct GroupedNoiseMetadata {
    pub(crate) function: crate::canonical_ir::CfgFunction,
    /// Output `i` is position `i` of [`CanonicalNoiseProcessValues::layout`].
    pub(crate) outputs: Vec<crate::canonical_ir::ValueId>,
    /// The operator sites whose outputs a periodic frame may supply, by the
    /// index the function names each by. Empty for a backend whose operators
    /// read the frame on their own ([`NoisePrimals::Evaluated`]).
    #[cfg_attr(
        any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")),
        allow(dead_code)
    )]
    pub(crate) sites: Vec<crate::vm::PeriodicOperatorSite>,
    /// The instruction that reads each filter of the function. Empty for a
    /// backend that compiles the read.
    #[cfg_attr(
        any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")),
        allow(dead_code)
    )]
    filters: NoiseFilters,
}

/// The instruction that reads each filter of a grouped-noise metadata
/// function, by the operator that owns its record.
type NoiseFilters = std::collections::HashMap<crate::canonical_ir::ExprId, Instruction>;

/// How the grouped-noise metadata reads a `ddt`, an `idt` or an `idtmod`: at
/// its operating-point value, or at the output a periodic frame supplies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoisePrimals {
    /// As the operator itself, which compiled code evaluates: outside a frame
    /// a small-signal analysis holds it at the operating-point value.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    Evaluated,
    /// As a value the evaluation is handed, for the interpreter, which keeps
    /// no operator's state.
    #[cfg_attr(
        any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")),
        allow(dead_code)
    )]
    Supplied,
}

/// Why a grouped-noise runtime plan could not be built.
///
/// The two arms are not degrees of severity, they are different facts, and
/// they are reported at different times.
pub(crate) enum NoisePlanFailure {
    /// The canonical artifact does not describe this compiled model: the
    /// identities disagree, the terminal layout differs, or the noise
    /// injections do not route the way the stamp programs do. Nothing about
    /// such an instance can be trusted, noise or otherwise, so construction
    /// refuses.
    Artifact(VmError),
    /// The artifact is the right one, and the canonical CFG cannot represent
    /// this model's *noise metadata* — a run-time array index behind a PSD,
    /// say, or metadata that reaches dynamic state. Only noise depends on
    /// that lowering, so the model is left constructible and the refusal
    /// moves to noise.
    Unlowerable(VmError),
}

impl NoisePlanFailure {
    /// What a noise analysis reports for this failure, without the error
    /// kind's own prefix: a compiled image carries it as text and reports it
    /// as the model error it was.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn detail(self) -> String {
        match self {
            Self::Artifact(VmError::InvalidModel(detail))
            | Self::Unlowerable(VmError::InvalidModel(detail)) => detail,
            Self::Artifact(error) | Self::Unlowerable(error) => error.to_string(),
        }
    }
}

/// Why a module's grouped-noise metadata could not be compiled, as its image
/// carries it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NoiseRefusal {
    /// The analog operators with state the metadata reads, by the names a
    /// module writes, when lowering it is what failed. The refusal names them.
    pub(crate) operators: Vec<String>,
    /// The cause in the compiler's own terms, for the debug log.
    pub(crate) detail: String,
}

impl From<String> for NoiseRefusal {
    fn from(detail: String) -> Self {
        Self {
            operators: Vec::new(),
            detail,
        }
    }
}

/// What a device instance holds in place of a grouped-noise runtime plan.
///
/// Planning is a property of the model's noise metadata alone, so it is
/// decided once at construction. A [`NoisePlanFailure::Unlowerable`] outcome
/// is *carried* rather than raised there: the same instance still stamps DC,
/// transient, and AC, none of which read noise metadata, and refusing to
/// build the device would take those analyses down over a construct only
/// noise depends on.
///
/// [`Self::Unavailable`] is never downgraded to the eager scalar PSD path.
/// That path evaluates each source's PSD without the CFG's activation and
/// reaching definitions, so a schema-1 model would silently get different
/// physics rather than an error.
#[derive(Debug, Clone)]
enum CanonicalNoisePlan {
    /// Not a grouped-noise instance: schema 0, or no syntactic noise source.
    NotRequired,
    Ready(std::sync::Arc<CanonicalNoiseRuntimePlan>),
    /// Planning failed; the stored error is what noise reports.
    Unavailable(std::sync::Arc<VmError>),
}

impl CanonicalNoisePlan {
    /// Plan `model`'s grouped noise from `artifact`.
    ///
    /// Planned eagerly, because the outcome depends only on the model and
    /// the artifact, but a lowering failure is *reported* lazily. A model
    /// whose noise metadata the canonical CFG cannot represent is still a
    /// valid device for every analysis that never reads that metadata, so
    /// that failure is carried on the instance and raised when noise is
    /// actually requested. An artifact that does not describe this model
    /// still refuses construction, because it invalidates the whole instance.
    /// What does not change either way is the landing contract: a schema-1
    /// instance never falls back to the eager scalar PSD path.
    fn for_model(
        model: &CompiledModel,
        artifact: Option<&CanonicalIrArtifact>,
    ) -> Result<Self, VmError> {
        if !Self::required_for(model) {
            return Ok(Self::NotRequired);
        }
        Ok(match artifact {
            Some(artifact) => match CanonicalNoiseRuntimePlan::build(artifact, model) {
                Ok(plan) => Self::Ready(std::sync::Arc::new(plan)),
                Err(NoisePlanFailure::Artifact(error)) => return Err(error),
                Err(NoisePlanFailure::Unlowerable(error)) => {
                    Self::Unavailable(std::sync::Arc::new(error))
                }
            },
            None => Self::Unavailable(std::sync::Arc::new(Self::missing_artifact())),
        })
    }

    /// Whether this model's noise must be evaluated through a canonical plan.
    /// Decided from the model alone so that construction and the per-frequency
    /// noise entry point cannot disagree about which path applies.
    fn required_for(model: &CompiledModel) -> bool {
        model.noise_process_schema >= 1 && !model.noise_sources.is_empty()
    }

    fn is_required(&self) -> bool {
        !matches!(self, Self::NotRequired)
    }

    /// Reported when a required plan has no canonical IR to be built from.
    fn missing_artifact() -> VmError {
        VmError::InvalidModel(
            "grouped Verilog-A noise requires canonical IR metadata; no legacy fallback is permitted"
                .into(),
        )
    }
}

/// Grouped-noise planning for a device under construction, on a thread of
/// its own where the platform has threads: lowering a large model's noise
/// metadata takes about as long as the rest of construction together.
enum NoisePlanning<'scope, 'env> {
    #[cfg(not(target_arch = "wasm32"))]
    Beside(std::thread::ScopedJoinHandle<'scope, Result<CanonicalNoisePlan, VmError>>),
    /// Planned in line when its outcome is taken.
    InLine(
        std::sync::Arc<CompiledModel>,
        Option<&'env CanonicalIrArtifact>,
        std::marker::PhantomData<&'scope ()>,
    ),
    /// Planned for an earlier instance of the same model and artifact.
    Checked(CanonicalNoisePlan),
}

impl<'scope, 'env> NoisePlanning<'scope, 'env> {
    fn start(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        model: &std::sync::Arc<CompiledModel>,
        artifact: Option<&'env CanonicalIrArtifact>,
    ) -> Self {
        let model = std::sync::Arc::clone(model);
        #[cfg(not(target_arch = "wasm32"))]
        if CanonicalNoisePlan::required_for(&model) && artifact.is_some() {
            return Self::Beside(
                scope.spawn(move || CanonicalNoisePlan::for_model(&model, artifact)),
            );
        }
        let _ = scope;
        Self::InLine(model, artifact, std::marker::PhantomData)
    }

    fn finish(self) -> Result<CanonicalNoisePlan, VmError> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Beside(planning) => planning
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Self::InLine(model, artifact, _) => CanonicalNoisePlan::for_model(&model, artifact),
            Self::Checked(plan) => Ok(plan),
        }
    }

    /// Wait out planning for a device that is refused anyway, whatever became
    /// of it: it may have read an artifact that failed validation.
    fn abandon(self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Self::Beside(planning) = self {
            let _ = planning.join();
        }
    }
}

/// What constructing a device derives from its model and canonical artifact
/// alone: the artifact checked against the model, the grouped-noise plan and
/// the model's [`ModelFacts`](model_facts::ModelFacts). For a large model
/// that costs more than the rest of construction together, so it is kept
/// while both are alive, and a design's further instances of the model take
/// it instead of repeating it.
///
/// An entry holds the model and the artifact weakly. While it does, neither
/// allocation can be reused, so a live `Arc` at the same address is the same
/// object. An entry whose model or artifact has been dropped is pruned.
struct CheckedModel {
    model: std::sync::Weak<CompiledModel>,
    artifact: std::sync::Weak<CanonicalIrArtifact>,
    noise_plan: CanonicalNoisePlan,
    facts: std::sync::Arc<model_facts::ModelFacts>,
}

static CHECKED_MODELS: std::sync::Mutex<Vec<CheckedModel>> = std::sync::Mutex::new(Vec::new());

impl CheckedModel {
    fn is(
        &self,
        model: &std::sync::Arc<CompiledModel>,
        artifact: &std::sync::Arc<CanonicalIrArtifact>,
    ) -> bool {
        std::ptr::eq(self.model.as_ptr(), std::sync::Arc::as_ptr(model))
            && std::ptr::eq(self.artifact.as_ptr(), std::sync::Arc::as_ptr(artifact))
    }

    /// The live entries.
    fn entries() -> std::sync::MutexGuard<'static, Vec<Self>> {
        let mut entries = CHECKED_MODELS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|entry| entry.model.strong_count() > 0 && entry.artifact.strong_count() > 0);
        entries
    }

    /// The noise plan and facts of a model and artifact an earlier instance
    /// checked.
    fn find(
        model: &std::sync::Arc<CompiledModel>,
        artifact: &std::sync::Arc<CanonicalIrArtifact>,
    ) -> Option<(CanonicalNoisePlan, std::sync::Arc<model_facts::ModelFacts>)> {
        Self::entries()
            .iter()
            .find(|entry| entry.is(model, artifact))
            .map(|entry| (entry.noise_plan.clone(), entry.facts.clone()))
    }

    /// Keep a model and artifact construction has checked, with their plan.
    fn keep(
        model: &std::sync::Arc<CompiledModel>,
        artifact: &std::sync::Arc<CanonicalIrArtifact>,
        noise_plan: &CanonicalNoisePlan,
        facts: &std::sync::Arc<model_facts::ModelFacts>,
    ) {
        let mut entries = Self::entries();
        if !entries.iter().any(|entry| entry.is(model, artifact)) {
            entries.push(Self {
                model: std::sync::Arc::downgrade(model),
                artifact: std::sync::Arc::downgrade(artifact),
                noise_plan: noise_plan.clone(),
                facts: facts.clone(),
            });
        }
    }
}

#[derive(Debug, Clone)]
struct EvaluatedCanonicalNoiseProcess {
    process_id: usize,
    active: bool,
    psd: f64,
    exponent: Option<f64>,
}

impl CanonicalNoiseRuntimePlan {
    /// Plan `model`'s grouped noise from `artifact`.
    ///
    /// A JIT build only checks the artifact against the model here: its
    /// metadata is lowered and compiled with the rest of the image, which a
    /// stored image spares every later run.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn build(
        artifact: &CanonicalIrArtifact,
        model: &CompiledModel,
    ) -> Result<Self, NoisePlanFailure> {
        GroupedNoiseMetadata::check_artifact(artifact, model)?;
        Ok(Self {
            processes: CanonicalNoiseProcessValues::layout(model),
        })
    }

    /// Plan `model`'s grouped noise from `artifact`, for the interpreter.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    fn build(
        artifact: &CanonicalIrArtifact,
        model: &CompiledModel,
    ) -> Result<Self, NoisePlanFailure> {
        let metadata = GroupedNoiseMetadata::build(artifact, model, NoisePrimals::Supplied)?;
        let used_branch_flows = metadata
            .function
            .values
            .iter()
            .filter_map(|value| match value.kind {
                crate::canonical_ir::CfgValueKind::BranchFlow(branch) => Some(usize::from(branch)),
                _ => None,
            })
            .collect();
        let branch_endpoints = artifact
            .mir
            .branches
            .iter()
            .map(|branch| {
                (
                    branch.pos_node.map(usize::from),
                    branch.neg_node.map(usize::from),
                )
            })
            .collect();
        Ok(Self {
            processes: CanonicalNoiseProcessValues::layout(model),
            evaluator: CanonicalNoiseEvaluator {
                function: metadata.function,
                outputs: metadata.outputs,
                sites: metadata.sites,
                filters: metadata.filters,
                branch_endpoints,
                used_branch_flows,
            },
        })
    }
}

impl GroupedNoiseMetadata {
    /// Whether `model` has grouped noise metadata at all.
    #[cfg(any(feature = "native", feature = "wasm-jit"))]
    pub(crate) fn required_for(model: &CompiledModel) -> bool {
        CanonicalNoisePlan::required_for(model)
    }

    /// Refuse an artifact that does not describe `model`'s terminals and noise
    /// routing. Cheap, and all a JIT build's construction asks.
    fn check_artifact(
        artifact: &CanonicalIrArtifact,
        model: &CompiledModel,
    ) -> Result<(), NoisePlanFailure> {
        crate::canonical_compat::validate_canonical_artifact_layout_for_model(model, artifact)
            .map_err(|detail| {
                NoisePlanFailure::Artifact(VmError::InvalidModel(format!(
                    "canonical grouped-noise artifact/model mismatch: {detail}"
                )))
            })?;
        Self::validate_compiled_injections(artifact, model).map_err(NoisePlanFailure::Artifact)?;
        let stimuli = &artifact.hir.ac_stimuli;
        if stimuli
            .keys()
            .next_back()
            .is_some_and(|&id| id as usize >= model.noise_sources.len())
            || model
                .noise_sources
                .iter()
                .enumerate()
                .any(|(index, source)| {
                    source.ac_quadrature.as_ref() != stimuli.get(&(index as u32))
                })
        {
            return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(
                "canonical AC stimulus routing does not match compiled model".into(),
            )));
        }
        if artifact.hir.module_name != model.name
            || artifact.hir.ports.len() != model.num_terminals
            || artifact
                .hir
                .ports
                .iter()
                .zip(&model.terminal_names)
                .any(|(canonical, compiled)| canonical.name != *compiled)
        {
            return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(
                "canonical grouped-noise HIR terminal layout does not match compiled model".into(),
            )));
        }
        Ok(())
    }

    /// Lower `model`'s grouped-noise metadata from `artifact`.
    ///
    /// Checks that the artifact is laid out like the model before it lowers
    /// anything, but leaves validating the artifact's own structure to device
    /// construction, which does that beside it.
    pub(crate) fn build(
        artifact: &CanonicalIrArtifact,
        model: &CompiledModel,
        primals: NoisePrimals,
    ) -> Result<Self, NoisePlanFailure> {
        Self::check_artifact(artifact, model)?;
        let cfg =
            crate::canonical_ir::CfgModel::noise_metadata_from_hir(&artifact.hir, &artifact.mir)
                .map_err(|diagnostics| {
                    NoisePlanFailure::Unlowerable(VmError::InvalidModel(format!(
                        "canonical grouped-noise CFG lowering failed: {diagnostics:?}"
                    )))
                })?;
        if cfg.noise_processes.len() != model.noise_sources.len() {
            return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(format!(
                "canonical grouped-noise process count {} does not match compiled count {}",
                cfg.noise_processes.len(),
                model.noise_sources.len()
            ))));
        }

        let mut wanted = Vec::new();
        let mut processes = Vec::with_capacity(cfg.noise_processes.len());
        for (expected, (lowered, compiled)) in cfg
            .noise_processes
            .iter()
            .zip(&model.noise_sources)
            .enumerate()
        {
            if lowered.process_id as usize != expected || compiled.process_id != expected {
                return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(format!(
                    "grouped-noise process IDs must be dense and identical at index {expected}: canonical={}, compiled={}",
                    lowered.process_id, compiled.process_id
                ))));
            }
            let compiled_kind = if compiled.table.is_some() {
                crate::canonical_ir::CanonicalNoiseSourceKind::Table
            } else if compiled.exponent_program.is_some() {
                crate::canonical_ir::CanonicalNoiseSourceKind::Flicker
            } else {
                crate::canonical_ir::CanonicalNoiseSourceKind::White
            };
            if lowered.kind != compiled_kind
                || lowered.log_interp
                    != compiled
                        .table
                        .as_ref()
                        .is_some_and(|(_, log_interp)| *log_interp)
                || lowered.label != compiled.name
                || lowered.exponent.is_some() != compiled.exponent_program.is_some()
                || lowered.table.len()
                    != compiled
                        .table
                        .as_ref()
                        .map_or(0, |(points, _)| points.len().saturating_mul(2))
            {
                return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(format!(
                    "canonical grouped-noise metadata shape disagrees for process {expected}"
                ))));
            }
            let mut place = |value| {
                wanted.push(value);
                wanted.len() - 1
            };
            processes.push(CanonicalNoiseProcessValues {
                process_id: expected,
                active: place(lowered.active),
                psd: place(lowered.psd),
                exponent: lowered.exponent.map(&mut place),
                table: lowered.table.iter().copied().map(place).collect(),
            });
        }
        let (function, outputs, _) =
            crate::canonical_ir::cfg_opt::optimize_with_tracking(&cfg.function, &wanted, &[]);
        // Noise is evaluated at the accepted operating point. A PSD that reads
        // a model's own `ddx` gets the derivative the stamp uses there, and a
        // `$limit`ed value is its converged argument, which is what the
        // evaluator reads for one; neither needs any history.
        let mut function =
            crate::canonical_ir::ad::resolve_ddx_readbacks(&function).map_err(|error| {
                NoisePlanFailure::Unlowerable(VmError::InvalidModel(format!(
                    "grouped-noise PSD/exponent metadata derivative failed: {error}"
                )))
            })?;
        Self::quiet_events(&mut function);
        let (sites, filters) = Self::freeze_operators(artifact, &mut function, primals)?;
        if processes != CanonicalNoiseProcessValues::layout(model) {
            return Err(NoisePlanFailure::Artifact(VmError::InvalidModel(
                "canonical grouped-noise metadata is not laid out as the compiled processes".into(),
            )));
        }
        Ok(Self {
            function,
            outputs,
            sites,
            filters,
        })
    }

    /// Fire no event of `function`. A measurement is no instant of its own: the
    /// point it is taken at has run its events, and every variable they set is
    /// read at the value it was accepted with.
    fn quiet_events(function: &mut crate::canonical_ir::CfgFunction) {
        use crate::canonical_ir::CfgValueKind;
        for value in &mut function.values {
            if matches!(
                value.kind,
                CfgValueKind::Cross { .. }
                    | CfgValueKind::Above { .. }
                    | CfgValueKind::Timer { .. }
            ) {
                value.kind = CfgValueKind::RealConstant(0.0);
            }
        }
    }

    /// Hold every `ddt`, `idt` and `idtmod` of `function` at the value
    /// `primals` reads it at, and their derivatives at zero. Returns the
    /// sites and the filters the function reads as [`NoisePrimals::Supplied`]
    /// ones.
    fn freeze_operators(
        artifact: &CanonicalIrArtifact,
        function: &mut crate::canonical_ir::CfgFunction,
        primals: NoisePrimals,
    ) -> Result<(Vec<crate::vm::PeriodicOperatorSite>, NoiseFilters), NoisePlanFailure> {
        use crate::canonical_ir::CfgValueKind;
        use crate::canonical_ir::frequency::{SuppliedOutputs, freeze_noise_primal};
        use crate::vm::{PeriodicOperatorKind as Kind, PeriodicOperatorSite};
        use std::collections::HashMap;

        if primals != NoisePrimals::Supplied {
            freeze_noise_primal(function, None);
            return Ok((Vec::new(), NoiseFilters::new()));
        }
        let state = crate::canonical_ir::CfgStateAllocation::build(&artifact.hir, function)
            .map_err(|errors| {
                NoisePlanFailure::Unlowerable(VmError::InvalidModel(format!(
                    "grouped-noise metadata state could not be allocated: {errors:?}"
                )))
            })?;
        let slot = |operator| {
            state.slot(operator).ok_or_else(|| {
                NoisePlanFailure::Unlowerable(VmError::InvalidModel(format!(
                    "grouped-noise metadata reads operator {operator} without a record"
                )))
            })
        };
        let mut sites = Vec::new();
        let mut filters = NoiseFilters::new();
        let (mut ddt, mut idt, mut idtmod) = (HashMap::new(), HashMap::new(), HashMap::new());
        for value in &function.values {
            let (operator, kind, index) = match value.kind {
                CfgValueKind::Ddt { operator, .. } => (operator, Kind::Derivative, &mut ddt),
                CfgValueKind::Idt { operator, .. } => (operator, Kind::Integral, &mut idt),
                CfgValueKind::IdtMod { operator, .. } => {
                    (operator, Kind::WrappedIntegral, &mut idtmod)
                }
                _ => {
                    if let Some(operator) = value.kind.state_site().map(|site| site.0)
                        && let Some(read) = Self::filter_read(&value.kind, slot(operator)? as usize)
                    {
                        filters.insert(operator, read);
                    }
                    continue;
                }
            };
            let slot = slot(operator)?;
            index.entry(operator).or_insert_with(|| {
                sites.push(PeriodicOperatorSite {
                    kind,
                    slot: slot as usize,
                });
                sites.len() - 1
            });
        }
        freeze_noise_primal(
            function,
            Some(SuppliedOutputs {
                ddt: &ddt,
                idt: &idt,
                idtmod: &idtmod,
            }),
        );
        Ok((sites, filters))
    }

    /// The instruction that reads the filter or the `last_crossing` of `kind`
    /// from its record in `slot`, or `None` for any other kind.
    fn filter_read(kind: &crate::canonical_ir::CfgValueKind, slot: usize) -> Option<Instruction> {
        use crate::canonical_ir::CfgValueKind;
        Some(match kind {
            CfgValueKind::Transition { .. } => Instruction::TransitionState(slot),
            CfgValueKind::Slew { .. } => Instruction::SlewState(slot),
            CfgValueKind::AbsDelay { max_delay, .. } => match max_delay {
                Some(_) => Instruction::AbsDelayStateMax(slot),
                None => Instruction::AbsDelayState(slot),
            },
            CfgValueKind::Laplace { .. } => Instruction::LaplaceState(slot),
            CfgValueKind::Zi {
                numerator,
                denominator,
                direct_assignment,
                ..
            } => Instruction::ZiState(Box::new(crate::codegen::ZiRuntimeLayout {
                filter_id: slot,
                numerator: numerator.layout(),
                denominator: denominator.layout(),
                direct_assignment: *direct_assignment,
            })),
            CfgValueKind::LastCrossing { .. } => Instruction::LastCrossingState(slot),
            _ => return None,
        })
    }

    fn validate_compiled_injections(
        artifact: &CanonicalIrArtifact,
        model: &CompiledModel,
    ) -> Result<(), VmError> {
        fn invalid(detail: impl Into<String>) -> VmError {
            VmError::InvalidModel(format!(
                "canonical grouped-noise artifact/model mismatch: {}",
                detail.into()
            ))
        }

        fn same_index(left: &StampIndex, right: &StampIndex) -> bool {
            match (left, right) {
                (StampIndex::Ground, StampIndex::Ground) => true,
                (StampIndex::Terminal(left), StampIndex::Terminal(right))
                | (StampIndex::Internal(left), StampIndex::Internal(right))
                | (StampIndex::Branch(left), StampIndex::Branch(right)) => left == right,
                _ => false,
            }
        }

        fn current_pair(
            model: &CompiledModel,
            program: &crate::codegen::StampProgram,
            program_idx: usize,
        ) -> Result<(StampIndex, StampIndex), VmError> {
            let mut pos = None;
            let mut neg = None;
            for location in &program.stamp_locations {
                if !matches!(location.col, StampIndex::Ground) {
                    return Err(invalid(format!(
                        "grouped-noise injection program {program_idx} has a non-ground current source column"
                    )));
                }
                let valid_row = match location.row {
                    StampIndex::Terminal(index) => index < model.num_terminals,
                    StampIndex::Internal(index) => index < model.internal_nodes,
                    StampIndex::Ground => true,
                    StampIndex::Branch(_) => false,
                };
                if !valid_row {
                    return Err(invalid(format!(
                        "grouped-noise injection program {program_idx} has an invalid current source row"
                    )));
                }
                if location.sign == -1.0 {
                    if pos.replace(location.row.clone()).is_some() {
                        return Err(invalid(format!(
                            "grouped-noise injection program {program_idx} has duplicate positive current rows"
                        )));
                    }
                } else if location.sign == 1.0 {
                    if neg.replace(location.row.clone()).is_some() {
                        return Err(invalid(format!(
                            "grouped-noise injection program {program_idx} has duplicate negative current rows"
                        )));
                    }
                } else {
                    return Err(invalid(format!(
                        "grouped-noise injection program {program_idx} has invalid current-row sign {}",
                        location.sign
                    )));
                }
            }
            match (pos, neg) {
                (Some(pos), Some(neg)) if !same_index(&pos, &neg) => Ok((pos, neg)),
                (Some(pos), None) if !matches!(&pos, StampIndex::Ground) => {
                    Ok((pos, StampIndex::Ground))
                }
                (None, Some(neg)) if !matches!(&neg, StampIndex::Ground) => {
                    Ok((StampIndex::Ground, neg))
                }
                _ => Err(invalid(format!(
                    "grouped-noise injection program {program_idx} does not identify a valid current branch"
                ))),
            }
        }

        for (process_index, source) in model.noise_sources.iter().enumerate() {
            for (injection_index, injection) in source.injections.iter().enumerate() {
                let program = model.stamp_programs.get(injection.program_idx).ok_or_else(|| {
                    invalid(format!(
                        "noise process {process_index} injection {injection_index} references missing stamp program {}",
                        injection.program_idx
                    ))
                })?;
                let equation = artifact
                    .mir
                    .equations
                    .get(injection.program_idx)
                    .ok_or_else(|| {
                        invalid(format!(
                            "noise process {process_index} injection {injection_index} references missing canonical equation {}",
                            injection.program_idx
                        ))
                    })?;
                if usize::from(equation.id) != injection.program_idx {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} references canonical equation {} whose identity is {}",
                        injection.program_idx, equation.id
                    )));
                }

                let expected_kind = if program.indirect {
                    crate::canonical_ir::MirEquationKind::Indirect
                } else if program.branch_ordinal.is_some() {
                    crate::canonical_ir::MirEquationKind::Potential
                } else {
                    crate::canonical_ir::MirEquationKind::Current
                };
                if equation.kind != expected_kind {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} equation kind does not match stamp program {}",
                        injection.program_idx
                    )));
                }
                if injection.branch_ordinal != program.branch_ordinal {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} branch ordinal does not match stamp program {}",
                        injection.program_idx
                    )));
                }
                let expected_is_current = match expected_kind {
                    crate::canonical_ir::MirEquationKind::Current => Some(true),
                    crate::canonical_ir::MirEquationKind::Potential => Some(false),
                    // Canonical MIR deliberately makes an indirect constraint
                    // orientation-free and does not retain whether its source
                    // access was a flow or potential. Both forms use the same
                    // branch-row noise and multiplicity convention.
                    crate::canonical_ir::MirEquationKind::Indirect => None,
                };
                if expected_is_current.is_some_and(|expected| injection.is_current != expected) {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} contribution kind does not match stamp program {}",
                        injection.program_idx
                    )));
                }
                let expected_rhs_sign: f64 = match expected_kind {
                    crate::canonical_ir::MirEquationKind::Potential => 1.0,
                    crate::canonical_ir::MirEquationKind::Current
                    | crate::canonical_ir::MirEquationKind::Indirect => -1.0,
                };
                if injection.rhs_sign.to_bits() != expected_rhs_sign.to_bits() {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} RHS sign {} does not match expected {expected_rhs_sign}",
                        injection.rhs_sign
                    )));
                }

                let (expected_pos, expected_neg) = match program.branch_ordinal {
                    Some(ordinal) => {
                        let branch = model.branch_sources.get(ordinal).ok_or_else(|| {
                            invalid(format!(
                                "noise process {process_index} injection {injection_index} references missing branch source {ordinal}"
                            ))
                        })?;
                        if branch.indirect != program.indirect {
                            return Err(invalid(format!(
                                "noise process {process_index} injection {injection_index} branch source kind does not match stamp program {}",
                                injection.program_idx
                            )));
                        }
                        (branch.pos.clone(), branch.neg.clone())
                    }
                    None => current_pair(model, program, injection.program_idx)?,
                };
                if !same_index(&injection.pos, &expected_pos)
                    || !same_index(&injection.neg, &expected_neg)
                {
                    return Err(invalid(format!(
                        "noise process {process_index} injection {injection_index} endpoints do not match stamp program {}",
                        injection.program_idx
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
impl CanonicalNoiseRuntimePlan {
    /// The metadata at the operating point `context` holds, on the
    /// interpreter: the build has no backend to compile it with. Under a
    /// periodic frame each site the frame lists reads its supplied output,
    /// and the frame records the site's input. A filter is read by the
    /// instruction the module's own evaluation reads it with.
    fn evaluate(
        &self,
        context: &mut VmContext,
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        let evaluator = &self.evaluator;
        let framed: Vec<Option<usize>> = evaluator
            .sites
            .iter()
            .map(|site| {
                let frame = context.periodic_frame.as_deref()?;
                frame.site(site.kind, site.slot)
            })
            .collect();
        let supplied: Vec<Option<f64>> = framed
            .iter()
            .map(|site| {
                let frame = context.periodic_frame.as_deref()?;
                site.map(|site| frame.output(site))
            })
            .collect();
        let mut node_potentials = context.voltages.clone();
        node_potentials.extend_from_slice(&context.internal_voltages);
        let mut branch_flows = vec![0.0; evaluator.branch_endpoints.len()];
        for &branch in &evaluator.used_branch_flows {
            let Some(&(pos, neg)) = evaluator.branch_endpoints.get(branch) else {
                return Err(VmError::InvalidModel(format!(
                    "canonical grouped-noise branch flow {branch} is outside the branch table"
                )));
            };
            let endpoint = |node: Option<usize>| -> Result<usize, VmError> {
                match node {
                    None => Ok(crate::expr_converter::GROUND_NODE),
                    Some(node) if node < context.voltages.len() => Ok(node),
                    Some(node) => Err(VmError::InvalidModel(format!(
                        "canonical grouped-noise metadata reads unsupported internal-node branch flow {node}"
                    ))),
                }
            };
            branch_flows[branch] = context.try_current(endpoint(pos)?, endpoint(neg)?)?;
        }
        let analyses =
            rspice_veriloga_runtime::active_analysis_query_names(context.analysis_query_mask())
                .map(SmolStr::new)
                .collect();
        let inputs = crate::canonical_ir::CfgEvalInputs {
            integral_derivatives: Default::default(),
            parameters: context.parameters.to_vec(),
            parameter_given: context
                .param_given
                .iter()
                .map(|given| *given != 0)
                .collect(),
            port_connected: context
                .port_connected
                .iter()
                .map(|connected| *connected != 0)
                .collect(),
            event_state: context.accepted_event_variables().to_vec(),
            node_potentials,
            branch_flows,
            branch_unknown_flows: context.branch_current_values.clone(),
            temperature: context.temperature,
            thermal_voltage: context.vt(),
            thermal_voltage_per_kelvin: context.thermal_voltage_per_kelvin,
            multiplicity: context.multiplicity,
            time: context.time,
            analyses,
            simparams: context.simulation_parameters,
            ddt: 0.0,
            ddt_scale: 0.0,
            idt: 0.0,
            idt_scale: 0.0,
            event_controls: Default::default(),
            staged: Vec::new(),
        };
        let mut read_filter = |operator, operands: &[f64]| {
            let read = evaluator
                .filters
                .get(&operator)
                .ok_or_else(|| format!("operator {operator} has no filter"))?;
            let mut instructions: Vec<_> = operands
                .iter()
                .map(|operand| Instruction::PushConst(*operand))
                .collect();
            // An omitted falling rate is the rising one negated.
            if let (Instruction::SlewState(_), &[_, max_rise]) = (read, operands) {
                instructions.push(Instruction::PushConst(-max_rise));
            }
            instructions.push(read.clone());
            Vm::new(context)
                .execute(&crate::codegen::BytecodeProgram { instructions })
                .map_err(|error| error.to_string())
        };
        let snapshot = crate::canonical_ir::cfg_eval::evaluate_on_device(
            &evaluator.function,
            &inputs,
            &supplied,
            &mut read_filter,
        )
        .map_err(|error| {
            VmError::InvalidNumericResult(format!(
                "canonical grouped-noise metadata evaluation failed: {error}"
            ))
        })?;
        if let Some(frame) = context.periodic_frame.as_deref_mut() {
            for value in &evaluator.function.values {
                if let crate::canonical_ir::CfgValueKind::PeriodicSiteOutput { site, input, .. } =
                    value.kind
                    && snapshot.value(value.id).is_some()
                    && let Some(site) = framed.get(site as usize).copied().flatten()
                    && let Some(input) = snapshot.value(input)
                {
                    frame.primal(site, input, None, None);
                }
            }
        }
        self.processes_from(|position| {
            evaluator
                .outputs
                .get(position)
                .and_then(|value| snapshot.value(*value))
                .ok_or_else(|| {
                    VmError::InvalidNumericResult(format!(
                        "canonical grouped-noise output {position} was not defined"
                    ))
                })
        })
    }
}

impl CanonicalNoiseRuntimePlan {
    /// Each process's metadata, from the outputs `read` returns by position.
    fn processes_from(
        &self,
        read: impl Fn(usize) -> Result<f64, VmError>,
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        self.processes
            .iter()
            .map(|process| {
                // Table outputs are evaluated for their lazy-path diagnostics
                // even though the compiled artifact owns the validated table.
                for &position in &process.table {
                    let _ = read(position)?;
                }
                let active = read(process.active)?;
                if !active.is_finite() {
                    return Err(VmError::InvalidNumericResult(format!(
                        "canonical grouped-noise activation for process {} is non-finite",
                        process.process_id
                    )));
                }
                Ok(EvaluatedCanonicalNoiseProcess {
                    process_id: process.process_id,
                    active: active != 0.0,
                    psd: read(process.psd)?,
                    exponent: process.exponent.map(&read).transpose()?,
                })
            })
            .collect()
    }
}

/// The variables an injection gain reads, closed over the noise replay that
/// computes them: what the replay before the gains must run, and nothing else.
///
/// Empty, not all-false, when no gain reads a variable: most compact models
/// have direct injections and need no replay at all, and do not allocate a
/// model-sized mask for it.
pub(crate) fn noise_gain_live_variables(model: &CompiledModel) -> std::sync::Arc<[bool]> {
    use crate::codegen::assignment_liveness::{
        AssignmentEffects, mark_program_variable_reads, propagate_live_assignment_slots,
    };
    let gains = || {
        model
            .noise_sources
            .iter()
            .flat_map(|source| &source.injections)
            .map(|injection| &injection.gain_program)
    };
    if !gains().any(|program| {
        program.instructions.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::PushVariable(_)
                    | Instruction::PushVariableDyn(_)
                    | Instruction::PushDiscreteVariableDyn(_)
                    | Instruction::PushPackedVariableDyn(_)
            )
        })
    }) {
        return std::sync::Arc::from([]);
    }
    let mut live = vec![false; model.num_variables];
    for program in gains() {
        mark_program_variable_reads(program, &mut live);
    }
    propagate_live_assignment_slots(
        model.noise_assignment_replay(),
        &mut live,
        AssignmentEffects::SkipTasks,
    );
    live.into()
}

impl VerilogADevice {
    /// Whether noise must be evaluated through the correlated per-frequency
    /// process API. Schema-1 devices must never enter the eager legacy scalar
    /// PSD path because that would bypass CFG activation/reaching definitions.
    pub fn uses_grouped_noise_processes(&self) -> bool {
        self.model.noise_process_schema >= 1
    }

    /// Whether this instance has at least one structurally routed grouped
    /// process. This is allocation-free and does not evaluate activation or
    /// PSD metadata, so analysis sweeps can skip no-noise instances safely.
    pub fn has_grouped_noise_processes(&self) -> bool {
        self.uses_grouped_noise_processes()
            && self
                .model
                .noise_sources
                .iter()
                .any(|source| !source.injections.is_empty())
    }

    /// Activation-independent catalog of grouped noise processes that can
    /// reach at least one circuit equation. The list is structural: raw PSDs
    /// are not evaluated, so inactive and final-step-only processes remain
    /// discoverable by contribution UIs and saved-result validators.
    pub fn grouped_noise_process_catalog(&self) -> Vec<(usize, String)> {
        if !self.has_grouped_noise_processes() {
            return Vec::new();
        }
        self.model
            .noise_sources
            .iter()
            .filter(|source| !source.injections.is_empty())
            .map(|source| {
                (
                    source.process_id,
                    source
                        .name
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("noise{}", source.process_id)),
                )
            })
            .collect()
    }

    /// Pass a finite value through; name the failing quantity otherwise.
    ///
    /// `context` runs only on the failure path: the stamp loops call this for
    /// every contribution and derivative of every evaluation, so the label is
    /// never formatted for a value that is finite.
    #[inline]
    fn finite_result(value: f64, context: impl FnOnce() -> String) -> Result<f64, VmError> {
        if value.is_finite() {
            Ok(value)
        } else {
            Err(VmError::InvalidNumericResult(format!(
                "{} evaluated to {value}",
                context()
            )))
        }
    }

    /// Audit one fused-driver result before any solver callback observes it.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    #[inline(always)]
    fn finite_stamp_value(
        value: f64,
        model: &CompiledModel,
        stamp: usize,
        entry: Option<usize>,
        phase: &'static str,
    ) -> Result<f64, VmError> {
        if value.is_finite() {
            return Ok(value);
        }
        Err(Self::non_finite_stamp_value(
            value, model, stamp, entry, phase,
        ))
    }

    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    #[cold]
    #[inline(never)]
    fn non_finite_stamp_value(
        value: f64,
        model: &CompiledModel,
        stamp: usize,
        entry: Option<usize>,
        phase: &'static str,
    ) -> VmError {
        let mut context = match entry {
            Some(entry) => format!("{phase} {stamp}:{entry}"),
            None => format!("{phase} {stamp}"),
        };
        if let Some(source) = model.contribution_source(stamp) {
            context.push_str(&format!(" ({source})"));
        }
        VmError::InvalidNumericResult(format!("{context} evaluated to {value}"))
    }

    /// A noise source's power at the operating point.
    ///
    /// A power that is not finite is refused, naming the source. A negative
    /// power is not an evaluation fault: a model may give a power the sign of
    /// the current it models. It contributes no noise, and the instance warns
    /// once per source.
    ///
    /// `label` names the source and runs only when it is reported.
    fn noise_power(
        value: f64,
        instance: &str,
        reports: &NegativeNoiseReports,
        label: impl FnOnce() -> String,
    ) -> Result<f64, VmError> {
        if !value.is_finite() {
            return Err(VmError::InvalidNumericResult(format!(
                "noise source '{}' power evaluated to {value}",
                label()
            )));
        }
        if value < 0.0 {
            if let Some(warning) = reports.first(instance, label(), value) {
                log::warn!("{warning}");
            }
            return Ok(0.0);
        }
        Ok(value)
    }

    /// Create a new device instance
    ///
    /// # Arguments
    /// * `name` - Instance name (e.g., "D1")
    /// * `model` - Compiled Verilog-A model. Pass an `Arc<CompiledModel>`
    ///   when instantiating a model many times: instances then share the
    ///   program and one JIT compilation.
    /// * `nodes` - Circuit node IDs for each terminal (0 = ground)
    pub fn new(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        nodes: &[usize],
    ) -> Self {
        Self::try_new(name, model, nodes).unwrap_or_else(|err| {
            panic!("Verilog-A device construction failed: {}", err);
        })
    }

    /// Checked constructor for callers that can surface dependent-parameter
    /// default failures as diagnostics instead of panicking or accepting a
    /// zero default.
    pub fn try_new(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        nodes: &[usize],
    ) -> Result<Self, VmError> {
        let model: std::sync::Arc<CompiledModel> = model.into();
        Self::try_new_inner(
            name,
            model,
            nodes,
            None,
            None,
            &[],
            Default::default(),
            &crate::NoPipelineControl,
        )
    }

    /// Checked constructor that compiles stamp values from canonical MIR when
    /// the native backend is available. Unsupported MIR is a construction
    /// error; the bytecode stamp path is not used as a fallback.
    pub fn try_new_with_canonical_ir(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        artifact: &CanonicalIrArtifact,
        nodes: &[usize],
    ) -> Result<Self, VmError> {
        Self::try_new_with_canonical_ir_and_control(
            name,
            model,
            artifact,
            nodes,
            &crate::NoPipelineControl,
        )
    }

    /// Construction with cancellation while waiting for a shared native
    /// compilation. An already-started native compilation finishes and remains
    /// reusable by other callers; cancellation does not discard their image.
    pub fn try_new_with_canonical_ir_and_control(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        artifact: &CanonicalIrArtifact,
        nodes: &[usize],
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        let model: std::sync::Arc<CompiledModel> = model.into();
        Self::try_new_inner(
            name,
            model,
            nodes,
            Some(artifact),
            None,
            &[],
            Default::default(),
            control,
        )
    }

    /// Apply instance overrides before resolving dependent defaults and ranges.
    /// Native and browser JIT construction requires the paired canonical artifact.
    pub fn try_new_with_parameters_and_control(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        artifact: Option<&CanonicalIrArtifact>,
        nodes: &[usize],
        parameters: &[(&str, f64)],
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        Self::try_new_inner(
            name,
            model.into(),
            nodes,
            artifact,
            None,
            parameters,
            Default::default(),
            control,
        )
    }

    /// Install the simulator environment before resolving dependent defaults.
    /// Later runtime updates do not implicitly recompute instance parameters.
    pub fn try_new_with_simulation_parameters_and_control(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        artifact: Option<&CanonicalIrArtifact>,
        nodes: &[usize],
        parameters: &[(&str, f64)],
        simulation_parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        Self::try_new_with_environment_and_control(
            name,
            model,
            artifact,
            nodes,
            parameters,
            InstanceEnvironment {
                simulation_parameters,
                ..Default::default()
            },
            control,
        )
    }

    /// Resolve the complete instance environment and all overrides together.
    pub fn try_new_with_environment_and_control(
        name: impl Into<SmolStr>,
        model: impl Into<std::sync::Arc<CompiledModel>>,
        artifact: Option<&CanonicalIrArtifact>,
        nodes: &[usize],
        parameters: &[(&str, f64)],
        environment: InstanceEnvironment<'_>,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        Self::try_new_inner(
            name,
            model.into(),
            nodes,
            artifact,
            None,
            parameters,
            environment,
            control,
        )
    }

    /// [`Self::try_new_with_simulation_parameters_and_control`] for one of a
    /// design's instances, whose model and artifact its other instances of
    /// the model share. What construction derives from the model and the
    /// artifact alone (the artifact compared with the model, the
    /// grouped-noise plan) is done for the first instance and taken by the
    /// rest while both are alive.
    pub fn try_new_shared_with_simulation_parameters_and_control(
        name: impl Into<SmolStr>,
        model: std::sync::Arc<CompiledModel>,
        artifact: Option<&VerifiedArtifact>,
        nodes: &[usize],
        parameters: &[(&str, f64)],
        simulation_parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        Self::try_new_shared_with_environment_and_control(
            name,
            model,
            artifact,
            nodes,
            parameters,
            InstanceEnvironment {
                simulation_parameters,
                ..Default::default()
            },
            control,
        )
    }

    /// Shared-artifact form of [`Self::try_new_with_environment_and_control`].
    pub fn try_new_shared_with_environment_and_control(
        name: impl Into<SmolStr>,
        model: std::sync::Arc<CompiledModel>,
        artifact: Option<&VerifiedArtifact>,
        nodes: &[usize],
        parameters: &[(&str, f64)],
        environment: InstanceEnvironment<'_>,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        Self::try_new_inner(
            name,
            model,
            nodes,
            artifact.map(|artifact| &**artifact),
            artifact.map(VerifiedArtifact::shared),
            parameters,
            environment,
            control,
        )
    }

    /// `shared_artifact`, when given, is `canonical_artifact`'s `Arc`, from a
    /// [`VerifiedArtifact`].
    #[allow(clippy::too_many_arguments)]
    fn try_new_inner(
        name: impl Into<SmolStr>,
        model: std::sync::Arc<CompiledModel>,
        nodes: &[usize],
        canonical_artifact: Option<&CanonicalIrArtifact>,
        shared_artifact: Option<&std::sync::Arc<CanonicalIrArtifact>>,
        parameters: &[(&str, f64)],
        environment: InstanceEnvironment<'_>,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        std::thread::scope(|scope| {
            Self::try_new_in_scope(
                scope,
                name,
                model,
                nodes,
                canonical_artifact,
                shared_artifact,
                parameters,
                environment,
                control,
            )
        })
    }

    /// [`Self::try_new_inner`], planning grouped noise on a thread of `scope`
    /// while the rest of the device is built.
    #[allow(clippy::too_many_arguments)]
    fn try_new_in_scope<'scope, 'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        name: impl Into<SmolStr>,
        model: std::sync::Arc<CompiledModel>,
        nodes: &[usize],
        canonical_artifact: Option<&'env CanonicalIrArtifact>,
        shared_artifact: Option<&std::sync::Arc<CanonicalIrArtifact>>,
        parameters: &[(&str, f64)],
        environment: InstanceEnvironment<'_>,
        control: &dyn crate::PipelineControl,
    ) -> Result<Self, VmError> {
        if control.is_cancelled() {
            return Err(VmError::CompilationCancelled);
        }
        if model
            .internal_state_nodes
            .iter()
            .any(|&node| node >= model.internal_nodes)
            || model
                .internal_state_nodes
                .windows(2)
                .any(|nodes| nodes[0] >= nodes[1])
        {
            return Err(VmError::InvalidModel(
                "invalid internal state node layout".into(),
            ));
        }
        if !rspice_veriloga_runtime::NatureTolerances::valid_layout(
            &model.node_tolerances,
            model.num_terminals,
            model.internal_nodes,
            &model.internal_state_nodes,
        ) {
            return Err(VmError::InvalidModel(
                "invalid node nature tolerance layout".into(),
            ));
        }
        Self::validate_compiled_assignment_layout(model.num_variables, &model.assignment_steps)?;
        Self::validate_compiled_assignment_layout(
            model.num_variables,
            &model.noise_assignment_steps,
        )?;
        let mut prologue = std::collections::HashMap::new();
        for &slot in &model.initialization_prologue_variables {
            if slot >= model.num_variables || prologue.insert(slot, 0usize).is_some() {
                return Err(VmError::InvalidModel(
                    "invalid initialization prologue variable layout".into(),
                ));
            }
        }
        for step in &model.assignment_steps {
            if let AssignmentStep::Assign(assignment) = step
                && let Some(count) = prologue.get_mut(&assignment.var_index)
            {
                *count += 1;
            }
        }
        if prologue.values().any(|&count| count != 1) {
            return Err(VmError::InvalidModel(
                "initialization prologue must name unique top-level assignments".into(),
            ));
        }
        // Planning starts beside the artifact's validation and is waited out
        // if that fails; its outcome is taken after the native image, so an
        // error it reports still comes before one compiling reports. An
        // earlier instance of the same shared model and artifact has done
        // both (`CheckedModel`), and this one takes its plan.
        let checked = shared_artifact.and_then(|artifact| CheckedModel::find(&model, artifact));
        let already_checked = checked.is_some();
        let (canonical_noise_plan, facts) = match checked {
            Some((plan, facts)) => (NoisePlanning::Checked(plan), facts),
            None => (
                NoisePlanning::start(scope, &model, canonical_artifact),
                model_facts::ModelFacts::of(&model),
            ),
        };
        // Validate before looking up a compiled image: a cache hit skips the
        // backend compiler, including its artifact checks.
        let compare = if shared_artifact.is_some() {
            crate::canonical_compat::validate_canonical_artifact_layout_for_model
        } else {
            crate::canonical_compat::validate_canonical_artifact_identity_for_model
        };
        if !already_checked
            && let Some(artifact) = canonical_artifact
            && let Err(detail) = compare(&model, artifact)
        {
            canonical_noise_plan.abandon();
            return Err(VmError::InvalidModel(format!(
                "canonical artifact/model mismatch: {detail}"
            )));
        }
        #[cfg(all(
            not(feature = "native"),
            not(all(feature = "wasm-jit", target_arch = "wasm32"))
        ))]
        if model.noise_process_schema >= 1 {
            Self::validate_portable_noise_assignment_split(&model)?;
        }

        let num_terminals = model.num_terminals;
        let supplied_terminals = nodes.len().min(num_terminals);

        // Build node mapping
        let mut node_mapping = vec![0; num_terminals];
        for (i, &node) in nodes.iter().enumerate() {
            if i < num_terminals {
                node_mapping[i] = node;
            }
        }

        // Create context with terminal count and internal nodes
        let num_internal_nodes = model.internal_nodes;
        let mut context = VmContext::with_internal_nodes(num_terminals, num_internal_nodes);
        context.simulation_parameters = environment.simulation_parameters;
        context.temperature = environment.temperature;
        context.thermal_voltage_per_kelvin = environment.thermal_voltage_per_kelvin;
        context.multiplicity = environment.multiplicity;
        validate_instance_environment(&context)?;
        context.port_connected = (0..num_terminals)
            .map(|terminal| u8::from(terminal < supplied_terminals))
            .collect();
        disconnect_terminals(&mut context, environment.unconnected_terminals)?;

        // Initialize parameters to their constant defaults; dependent
        // defaults are resolved after instance parameters are applied
        let name: SmolStr = name.into();
        for (i, param) in model.parameters.iter().enumerate() {
            let value = if let Some(input) = &param.instance_string {
                if name.is_empty() {
                    return Err(VmError::ParameterValue(
                        "$simparam$str(\"instance\") requires a nonempty instance name".into(),
                    ));
                }
                input.index(&name)
            } else {
                param.default
            };
            context.set_param(i, value);
        }
        context.param_given = model
            .parameters
            .iter()
            .map(|parameter| u8::from(parameter.elaboration_given.unwrap_or(false)))
            .collect();
        context.variables.resize(model.num_variables, 0.0);
        context.configure_event_state_variables(&model.event_state_variables)?;
        context.configure_system_calls(&model.analog_system_calls, &name);
        // A name the module's string table lacks may be read from a file.
        for (index, param) in model.parameters.iter().enumerate() {
            if let Some(input) = &param.instance_string
                && context.parameters[index] < 0.0
                && let Some(held) = context
                    .analog_system
                    .as_deref()
                    .and_then(|system| system.hold_string(&format!("{name}{}", input.suffix)))
            {
                context.set_param(index, held);
            }
        }
        if let Some(artifact) = canonical_artifact {
            context.configure_digital_events(
                artifact
                    .hir
                    .discrete_edges
                    .iter()
                    .map(|edge| usize::from(edge.value)),
                &model.variable_names,
            )?;
            let slots = crate::analog_occurrences::counter_slots(&model, artifact)?;
            if !slots.is_empty() {
                context.analog_occurrences = Some(Box::new(
                    crate::analog_occurrences::AnalogOccurrenceJournal::new(&slots),
                ));
            }
        }
        context.configure_evaluation_inputs(
            &model.evaluation_input_variables,
            &model.evaluation_input_derivatives,
            &model.event_state_derivatives,
        )?;
        context.configure_integral_origins(&model.variable_names);
        if model
            .switch_branch_variables
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
            || model
                .switch_branch_variables
                .iter()
                .any(|slot| model.event_state_variables.binary_search(slot).is_err())
        {
            return Err(VmError::InvalidRuntimeConfiguration(
                "switch-branch variables must be sorted, unique event-state slots".into(),
            ));
        }
        // Stateful runtime data referenced by the bytecode lives in the
        // per-instance context (the model stays immutable and shared)
        context.lookup_tables = model.lookup_tables.clone().into();
        context.laplace_filters = model.laplace_filters.clone();
        context.zi_filters = model.zi_filters.clone();
        let layout = facts.runtime_layout(&model);
        layout.allocate(&mut context, &model)?;
        let timer_sites = layout.timer_sites(&model, canonical_artifact)?;
        if timer_sites > 0 {
            context.timer_firings.configure(timer_sites);
            context.timer_firings.explicit_tolerances = model.timer_explicit_tolerances.clone();
            context.timer_firings.live_enables =
                facts.in_place_steps(&model).live_timer_enables.clone();
        }
        if !context.cross_detectors.is_empty() {
            // Standalone hosts can start before a circuit publishes a
            // floor. Even their final interval must support integration.
            for detector in &mut context.cross_detectors {
                detector
                    .set_analog_step_floor(rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR);
            }
            for (&site, &(direction, enable)) in
                &facts.in_place_steps(&model).live_detector_controls
            {
                if let Some(detector) = context.cross_detectors.get_mut(site) {
                    detector.configure_live_controls(direction, enable);
                }
            }
        }

        #[cfg(feature = "native")]
        let native_model = match canonical_artifact {
            Some(artifact) => Self::try_native_compile_with_canonical_ir(
                &model,
                artifact,
                facts.native_layout(&model),
                control,
            ),
            #[cfg(feature = "native-bytecode-contract-tests")]
            None => Self::try_native_compile(&model, control),
            #[cfg(not(feature = "native-bytecode-contract-tests"))]
            None => Err(Self::missing_canonical_ir_native_error()),
        };
        let canonical_noise_plan = canonical_noise_plan.finish()?;
        if !already_checked && let Some(artifact) = shared_artifact {
            CheckedModel::keep(&model, artifact, &canonical_noise_plan, &facts);
        }
        #[cfg(feature = "native")]
        let native_model = native_model?;
        #[cfg(feature = "native")]
        if let Some(compiled) = native_model.evaluated_variables() {
            // A `$discontinuity` of a deferred event pass is kept beside them.
            context.declare_evaluated_variables(
                compiled.iter().copied().chain(facts.discontinuity_slot),
            );
        }

        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm_jit_model = match canonical_artifact {
            Some(artifact) => Self::try_wasm_compile_with_canonical_ir(&model, artifact)?,
            None => {
                return Err(VmError::WasmJit(
                    "VerilogADevice::try_new requires canonical IR when browser WASM JIT execution is enabled; use try_new_with_canonical_ir; no interpreter fallback"
                        .to_owned(),
                ));
            }
        };

        #[cfg(feature = "native")]
        let one_step_dae_split_safe = native_model.one_step_dae_split_safe();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let one_step_dae_split_safe = wasm_jit_model.one_step_dae_split_safe();
        #[cfg(all(
            not(feature = "native"),
            not(all(feature = "wasm-jit", target_arch = "wasm32"))
        ))]
        let one_step_dae_split_safe = canonical_artifact.is_some_and(|artifact| {
            crate::canonical_ir::charge::validated_one_step_split(&model, artifact)
        });

        let num_branch_unknowns = model.branch_sources.len();
        let num_stamp_programs = model.stamp_programs.len();
        let mut device = Self {
            name,
            model,
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            stamp_prefixes: None,
            jacobian_cache: None,
            context,
            digital_event_rounds: None,
            node_mapping: std::sync::Arc::new(node_mapping),
            internal_node_indices: std::sync::Arc::new(vec![0; num_internal_nodes]),
            internal_node_names: std::sync::Arc::from([]),
            num_internal_nodes,
            branch_current_indices: std::sync::Arc::new(vec![0; num_branch_unknowns]),
            program_active: vec![true; num_stamp_programs].into(),
            branch_active: vec![true; num_branch_unknowns].into(),
            branch_equation_abstols: std::sync::Arc::default(),
            integration_controls: Vec::new(),
            matrix_indices: std::sync::Arc::default(),
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            fused_program_active: vec![1; num_stamp_programs].into(),
            canonical_noise_plan,
            noise_mode: crate::vm::VerilogAEvaluationMode::SmallSignal,
            negative_noise_reports: NegativeNoiseReports::default(),
            one_step_dae_split_safe,
            needs_reactive_replay: false,
            facts,
            delay_inputs: None,
            #[cfg(feature = "native")]
            native_model,
            #[cfg(feature = "frame-oracle")]
            frame_oracle_artifact: shared_artifact.cloned().or_else(|| {
                canonical_artifact.map(|artifact| std::sync::Arc::new(artifact.clone()))
            }),
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm_jit_model,
            prev_discontinuity: false,
            dynamic_charge_slots: std::sync::Arc::default(),
            dynamic_charge_third_back: Vec::new(),
            dynamic_charge_rotation_scratch: Vec::new(),
            ddt_intervals: [0.0; 2],
        };
        device.resolve_dynamic_charge_slots();
        device.context.branch_current_values = vec![0.0; num_branch_unknowns];
        device.rebuild_matrix_indices();
        let mut overrides = rspice_veriloga_runtime::ParameterOverrideNames::default();
        for &(parameter, value) in parameters {
            let Some(index) = device.model.parameter_index(parameter) else {
                return Err(VmError::ParameterValue(format!(
                    "unknown parameter '{parameter}' for model '{}'",
                    device.model.name,
                )));
            };
            let declared = &device.model.parameters[index];
            if parameters.len() > 1 && !declared.aliases.is_empty() {
                overrides
                    .record(index, false, &declared.name, parameter)
                    .map_err(VmError::ParameterValue)?;
            }
            device
                .try_set_parameter_at(index, value)
                .map_err(|error| VmError::ParameterValue(error.to_string()))?;
        }
        // A failed construction discards the device, so no rollback copy
        // of the newly allocated context is needed.
        if !Self::collecting_browser_models() {
            device.resolve_parameter_defaults_inner()?;
        }
        if control.is_cancelled() {
            return Err(VmError::CompilationCancelled);
        }
        Ok(device)
    }

    fn validate_compiled_assignment_layout(
        num_variables: usize,
        assignment_steps: &[crate::codegen::AssignmentStep],
    ) -> Result<(), VmError> {
        const MAX_COMPILED_ASSIGNMENT_STEPS: usize = 4_194_304;

        let mut pending = vec![(assignment_steps, true, false)];
        let mut visited = 0_usize;
        while let Some((steps, top_level, initialization)) = pending.pop() {
            for step in steps {
                visited = visited.checked_add(1).ok_or_else(|| {
                    VmError::InvalidModel("assignment-step count overflow".into())
                })?;
                if visited > MAX_COMPILED_ASSIGNMENT_STEPS {
                    return Err(VmError::InvalidModel(format!(
                        "assignment-step count exceeds safety limit {MAX_COMPILED_ASSIGNMENT_STEPS}"
                    )));
                }

                match step {
                    crate::codegen::AssignmentStep::Task(task) => {
                        if task.initialization != initialization {
                            return Err(VmError::InvalidModel(
                                "analog task initialization flag disagrees with its execution phase".into(),
                            ));
                        }
                        if !task.is_executable() {
                            return Err(VmError::InvalidModel(
                                "invalid analog task call shape".into(),
                            ));
                        }
                    }
                    crate::codegen::AssignmentStep::Assign(assignment) => {
                        if assignment.var_index >= num_variables {
                            return Err(VmError::InvalidModel(format!(
                                "assignment target variable {} is outside declared variable storage length {num_variables}",
                                assignment.var_index
                            )));
                        }
                    }
                    crate::codegen::AssignmentStep::AssignIndexed { base, len, .. } => {
                        if *len == 0 {
                            return Err(VmError::InvalidModel(
                                "indexed assignment declares a zero-length variable range".into(),
                            ));
                        }
                        let end = base.checked_add(*len).ok_or_else(|| {
                            VmError::InvalidModel(
                                "indexed assignment variable range overflows address space".into(),
                            )
                        })?;
                        if end > num_variables {
                            return Err(VmError::InvalidModel(format!(
                                "indexed assignment variable range [{base}:{end}) exceeds declared variable storage length {num_variables}"
                            )));
                        }
                    }
                    crate::codegen::AssignmentStep::Loop { body, .. } => {
                        pending.push((body, false, initialization))
                    }
                    crate::codegen::AssignmentStep::Initialization { phase, body } => {
                        if !top_level
                            || *phase == rspice_veriloga_runtime::AnalogEvaluationPhase::Evaluation
                        {
                            return Err(VmError::InvalidModel(
                                "initialization must be a top-level declaration or initialization phase".into(),
                            ));
                        }
                        pending.push((body, false, true));
                    }
                }
            }
        }

        Ok(())
    }

    /// Native construction requires the authoritative canonical artifact.
    #[cfg(all(feature = "native", not(feature = "native-bytecode-contract-tests")))]
    fn missing_canonical_ir_native_error() -> VmError {
        VmError::NativeJit(
            "VerilogADevice::try_new requires canonical IR when native JIT is enabled; use try_new_with_canonical_ir; no interpreter fallback"
                .to_string(),
        )
    }

    #[cfg(feature = "native")]
    fn native_runtime_error_to_vm(error: crate::native::NativeRuntimeError) -> VmError {
        match error.kind {
            crate::native::NativeRuntimeErrorKind::NativeJit => VmError::NativeJit(error.message),
            crate::native::NativeRuntimeErrorKind::InvalidNumericResult => {
                VmError::InvalidNumericResult(error.message)
            }
            crate::native::NativeRuntimeErrorKind::Aborted => VmError::Aborted,
        }
    }

    /// [`Self::native_runtime_error_to_vm`] for a kernel that evaluates
    /// contributions: a non-finite one is named by where it was written.
    #[cfg(feature = "native")]
    fn native_kernel_error_to_vm(
        model: &CompiledModel,
        mut error: crate::native::NativeRuntimeError,
    ) -> VmError {
        if let Some(index) = error.contribution {
            error.message = format!(
                "{} evaluated to a non-finite value (NaN or infinity)",
                model.contribution_label(index)
            );
        }
        Self::native_runtime_error_to_vm(error)
    }

    #[cfg(feature = "native-bytecode-contract-tests")]
    fn try_native_compile(
        model: &std::sync::Arc<CompiledModel>,
        control: &dyn crate::PipelineControl,
    ) -> Result<std::sync::Arc<NativeModel>, VmError> {
        let cache_key = NativeCompileCacheKey::Bytecode {
            source_digest: model.source_digest.clone(),
            module: model.name.clone(),
            owner: std::sync::Arc::downgrade(model),
        };
        Self::try_native_compile_cached(model, cache_key, control, |model, _| {
            crate::native::compile_native(model)
        })
    }

    #[cfg(feature = "native")]
    fn try_native_compile_with_canonical_ir(
        model: &std::sync::Arc<CompiledModel>,
        artifact: &CanonicalIrArtifact,
        layout: CompiledModelLayoutIdentity,
        control: &dyn crate::PipelineControl,
    ) -> Result<std::sync::Arc<NativeModel>, VmError> {
        let cache_key = NativeCompileCacheKey::CanonicalMir {
            role: NativeCompileRole::Evaluation,
            mir_digest: artifact.mir_digest.clone(),
            source_digest: model.source_digest.clone(),
            module: model.name.clone(),
            layout: layout.0,
        };
        Self::try_native_compile_cached(model, cache_key, control, |model, key| {
            crate::native::evaluation_image(model, artifact, key)
        })
    }

    /// The observation image for this model, compiled on first use.
    ///
    /// Shared through the same process-wide cache as the evaluation image and
    /// under the same byte budget and eviction, because it is the same kind of
    /// thing: committed executable pages keyed on the content that produced
    /// them. One model compiles it once however many instances read a variable
    /// back, and a deck that never reads one never compiles it at all.
    #[cfg(feature = "native")]
    fn try_native_observation_compile(
        model: &std::sync::Arc<CompiledModel>,
        artifact: &CanonicalIrArtifact,
    ) -> Result<std::sync::Arc<NativeModel>, VmError> {
        let cache_key = NativeCompileCacheKey::CanonicalMir {
            role: NativeCompileRole::Observation,
            mir_digest: artifact.mir_digest.clone(),
            source_digest: model.source_digest.clone(),
            module: model.name.clone(),
            layout: compiled_model_layout_identity(model).0,
        };
        Self::try_native_compile_cached(
            model,
            cache_key,
            &crate::NoPipelineControl,
            |model, key| crate::native::observation_image(model, artifact, key),
        )
    }

    #[cfg(feature = "native")]
    fn try_native_compile_cached(
        model: &std::sync::Arc<CompiledModel>,
        cache_key: NativeCompileCacheKey,
        control: &dyn crate::PipelineControl,
        compile: impl FnOnce(
            &CompiledModel,
            &NativeCompileCacheKey,
        ) -> crate::native::JitResult<NativeModel>,
    ) -> Result<std::sync::Arc<NativeModel>, VmError> {
        static NATIVE_CACHE: std::sync::OnceLock<NativeCompileCache> = std::sync::OnceLock::new();
        let compiled_key = cache_key.clone();
        NATIVE_CACHE
            .get_or_init(NativeCompileCache::default)
            .get_or_compile(cache_key, control, || {
                #[cfg(all(test, target_arch = "x86_64"))]
                NATIVE_COMPILE_LOG
                    .lock()
                    .expect("native compile log")
                    .push(model.name.to_string());

                match compile(model.as_ref(), &compiled_key) {
                    Ok(native) => {
                        log::info!("[JIT] Model '{}' compiled to native code", model.name);
                        Ok(std::sync::Arc::new(native))
                    }
                    Err(error) => {
                        let msg = error.to_string();
                        log::warn!(
                            "[JIT] Native compilation failed for '{}': {}",
                            model.name,
                            msg
                        );
                        Err(msg)
                    }
                }
            })
    }

    /// The browser executable for `model`, from the worker's model cache,
    /// taken for this device's build.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn try_wasm_compile_with_canonical_ir(
        model: &std::sync::Arc<CompiledModel>,
        artifact: &CanonicalIrArtifact,
    ) -> Result<std::sync::Arc<WasmJitExecutable>, VmError> {
        let (executable, module) =
            cached_browser_model(model, artifact).map_err(VmError::WasmJit)?;
        crate::wasm_jit::admit_browser_model(&module, &model.name).map_err(VmError::WasmJit)?;
        Ok(executable)
    }

    /// Check if this device is using native compiled code.
    ///
    /// In native-feature builds, construction succeeds only with a complete
    /// native image, so every constructed device reports true.
    #[cfg(feature = "native")]
    pub fn is_using_native(&self) -> bool {
        true
    }

    /// Set the instance multiplicity (`m=` / $mfactor): the device stamps
    /// as m parallel copies. Non-positive values are rejected.
    pub fn set_multiplicity(&mut self, m: f64) {
        self.try_set_multiplicity(m).unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' multiplicity update failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Re-resolve non-overridden defaults, constraints and static guards as
    /// one update. None of these setup expressions runs on the stamp path.
    fn try_update_environment(
        &mut self,
        update: impl FnOnce(&mut VmContext) -> Result<(), VmError>,
    ) -> Result<(), VmError> {
        let previous = self.context.clone();
        let result = (|| {
            update(&mut self.context)?;
            validate_instance_environment(&self.context)?;
            self.context.analysis_initialized = false;
            self.context.numerical_evaluation_valid = false;
            if !Self::collecting_browser_models() {
                self.resolve_parameter_defaults_inner()?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.context = previous;
        }
        result
    }

    /// Checked multiplicity update. The previous context remains intact when
    /// validation or a dependent setup expression fails.
    pub fn try_set_multiplicity(&mut self, m: f64) -> Result<(), VmError> {
        if self.context.multiplicity == m {
            return Ok(());
        }
        self.try_update_environment(|context| {
            context.multiplicity = m;
            Ok(())
        })
    }

    /// Instance multiplicity ($mfactor)
    pub fn multiplicity(&self) -> f64 {
        self.context.multiplicity
    }

    /// Maximum next transient step requested by `$bound_step` or a scheduled
    /// timer, sampled-filter, or slew catch-up event during the latest
    /// evaluation.
    pub fn transient_bound_step(&self) -> Option<f64> {
        self.try_transient_bound_step().unwrap_or_else(|error| {
            panic!(
                "Verilog-A device '{}' model '{}' transient breakpoint failed: {}",
                self.name, self.model.name, error
            )
        })
    }

    /// Checked transient bound for callers that surface event-scheduling
    /// errors instead of panicking.
    pub fn try_transient_bound_step(&self) -> Result<Option<f64>, VmError> {
        self.try_transient_bound_step_at_landing(None)
    }

    /// The stepper can deliver a timer, sample or transition corner on a
    /// later representable instant. Move the event's bound to that landing
    /// before comparing it with an independent `$bound_step` request.
    #[doc(hidden)]
    pub fn try_transient_bound_step_at_landing(
        &self,
        landing: Option<f64>,
    ) -> Result<Option<f64>, VmError> {
        let model_bound = match self
            .facts
            .bound_step_slot
            .and_then(|slot| self.context.variables.get(slot).copied())
        {
            None | Some(f64::INFINITY) => None,
            Some(bound) if bound.is_finite() && bound >= 0.0 => Some(bound),
            Some(bound) => {
                return Err(VmError::InvalidNumericResult(format!(
                    "$bound_step request must be finite and non-negative (or the internal +inf sentinel), got {bound}"
                )));
            }
        };
        let event_bound = self
            .context
            .transient_event_time()?
            .map(|target| landing.map_or(target, |time| time.max(target)))
            .map(|target| target - self.context.time)
            .filter(|bound| bound.is_finite() && *bound > 0.0);
        Ok([model_bound, event_bound]
            .into_iter()
            .flatten()
            .reduce(f64::min))
    }

    /// Whether a `cross` or `above` of this device fired at or after `time`
    /// in its accepted history.
    ///
    /// Asked with the start of the interval just accepted, this says whether
    /// that interval fired one. A landing on an interior root that fired
    /// nothing stopped short of the root it was chasing.
    pub fn cross_event_fired_since(&self, time: f64) -> bool {
        self.context.cross_event_fired_since(time)
    }

    /// Earliest exact absolute runtime event owned by accepted operator state.
    pub fn try_transient_event_time(&self) -> Result<Option<f64>, VmError> {
        self.context.transient_event_time()
    }

    /// Earliest interior `cross`/`above` root requested by the latest complete
    /// transient evaluation. Unlike a next-step bound, this asks the solver to
    /// reject the current endpoint and retry inside the attempted interval.
    pub fn try_transient_event_refinement_time(&self) -> Result<Option<f64>, VmError> {
        if self.context.analysis_type != 2 {
            return Ok(None);
        }
        self.context.cross_event_refinement_time()
    }

    /// Interior transition corner that a newly observed discrete step
    /// requires us to resolve. Landing here runs no crossing event body.
    pub fn transition_corner_refinement_time(&self) -> Option<f64> {
        if self.model.transition_tolerances.is_empty() || self.context.analysis_type != 2 {
            return None;
        }
        self.context
            .transition_filters
            .iter()
            .filter_map(|filter| filter.candidate_refinement_time())
            .reduce(f64::min)
    }

    #[inline]
    fn discontinuity_flags(&self) -> Option<f64> {
        self.facts
            .discontinuity_slot
            .and_then(|slot| self.context.variables.get(slot).copied())
    }

    /// Carry procedural assignments, journals and solver requests across
    /// the digital regions of one point. Never advance integration history.
    fn evaluate_rounds<T>(
        &mut self,
        rounds: &DigitalEventRounds,
        mut evaluate: impl FnMut(&mut Self) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        let mut flags = 0;
        let mut bound = f64::INFINITY;
        let mut timer = f64::INFINITY;
        let mut last = None;
        let preview = self.context.begin_explicit_rounds();
        let consumed = (!preview).then(|| self.context.consumed_digital_edges());
        let mut pending = false;
        // Active previews and the numerical candidate must execute the
        // identical sequence up to each return to the digital scheduler.
        // A coincident detector is a separate, settled-region operation.
        for round in 0..=rounds.len() {
            let settle = round == rounds.len();
            if settle && (preview || !pending) {
                break;
            }
            if round != 0 {
                if settle {
                    self.context.settle_event_pass(consumed.as_deref().unwrap());
                } else {
                    self.context.continue_event_pass();
                }
                self.context.analysis_initial_step = false;
                self.context.analysis_final_step = false;
            }
            if let Some(samples) = rounds.get(round) {
                for &(slot, value) in samples {
                    self.sample_discrete_state(slot, value)?;
                }
            }
            last = Some(evaluate(self)?);
            pending |= self.context.deferred_an_event();
            self.validate_discontinuity_state()?;
            flags |= self.discontinuity_flags().unwrap_or_default() as u8;
            if let Some(slot) = self.facts.bound_step_slot {
                bound = bound.min(self.context.variables[slot]);
            }
            timer = timer.min(self.context.timer_event_bound);
        }
        self.context.clear_event_continuation();
        if let Some(slot) = self.facts.discontinuity_slot {
            self.context
                .variables
                .write_evaluated(slot, f64::from(flags));
        }
        if let Some(slot) = self.facts.bound_step_slot {
            self.context.variables.write_evaluated(slot, bound);
        }
        self.context.timer_event_bound = timer;
        Ok(last.expect("empty round lists are filtered on installation"))
    }

    /// At an operating point the equations must see the event result right
    /// away. Rebuild each Newton candidate from the same accepted inputs
    /// and only publish the last round's equations. This path does not need
    /// a fictitious positive integration interval.
    fn evaluate_initial_rounds<T>(
        &mut self,
        evaluate: impl FnMut(&mut Self) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        let rounds = self
            .digital_event_rounds
            .clone()
            .expect("checked by caller");
        let initial = self.context.analysis_initial_step;
        let end = self.context.analysis_final_step;
        let preview = self.context.previewing_explicit_events();
        let origin = self.context.accepted_event_variables().to_vec();
        let result = self.evaluate_rounds(&rounds, evaluate);
        self.context.analysis_initial_step = initial;
        self.context.analysis_final_step = end;
        self.context.preview_explicit_events(preview);
        self.context.restore_event_inputs(origin);
        for samples in rounds.iter() {
            for &(slot, _) in samples {
                if let Some(value) = self.discrete_state_value(slot) {
                    self.context.variables.write_evaluated(slot, value);
                }
            }
        }
        if result.is_ok() {
            self.stage_startup_timer_bound()?;
        }
        result
    }

    /// While asserted, use the IC as the companion's origin directly. A
    /// reset discards the rate and both multistep samples before any
    /// later digital region can release it, including at the same time.
    /// Only candidate lanes change, so a rejected trial needs no repair.
    fn rebase_held_integrals(&mut self) {
        if self.context.analysis_type != 2
            || !self.context.state_integration_coefficients_ref().active
            || !self.context.evaluation_mode.dynamic_operators_enabled()
            || self.context.periodic_frame.is_some()
        {
            return;
        }
        for binding in &self.facts.runtime_layout(&self.model).integral_resets {
            let state = binding.state;
            if self.context.state_candidate_valid.get(state)
                != Some(&crate::vm::INTEGRATION_CANDIDATE_VALID)
            {
                continue;
            }
            if self.context.variables[binding.reset] != 0.0 {
                let ic = self.context.variables[binding.initial];
                self.context.variables.write_evaluated(binding.origin, 0.0);
                self.context.state_values[state] = ic;
                self.context.state_older_candidate[state] = ic;
                self.context.state_derivatives[state] = 0.0;
            }
        }
    }

    /// Run the analog events the evaluation just made deferred, at its own
    /// point, and keep what they leave as the evaluation's candidate. Nothing
    /// runs, and nothing is cloned, when it deferred none.
    ///
    /// A transient trial solves the left limit of its endpoint: its `timer`,
    /// `cross`, `above` and discrete edge or change events ran no body
    /// ([`crate::vm::VmContext::gate_analog_event`]). The events take effect
    /// at the point, so their bodies run once here, on a copy evaluated again
    /// with the same inputs and every event firing in place: each body reads
    /// `$abstime`, the analog values and every operator output at their left
    /// limit there, with the settled discrete values for event reads.
    /// Only what the bodies leave is kept — the event-state lane,
    /// the task and assignment journals, solver hints and the next timer
    /// — so the trial's equations and the operator histories it commits
    /// are the left limit's, while its tasks, a `$finish` among them, and a
    /// mixed module's analog occurrences are the event's, inside the trial
    /// that finds it. A lane that moved restarts integration from the point
    /// and is solved again one edge completion later
    /// ([`Self::accepted_event_step`]). A rejected trial keeps none of it: the
    /// next evaluation starts from the accepted state.
    fn run_deferred_event_pass(
        &mut self,
        mut evaluate: impl FnMut(&mut Self) -> Result<(), VmError>,
    ) -> Result<(), VmError> {
        self.rebase_held_integrals();
        if !self.context.deferred_an_event() {
            self.context.event_newton_retry = None;
            if !self.takes_time_step() {
                self.stage_startup_timer_bound()?;
            }
            return Ok(());
        }
        let mut pass = self.event_image(EventImage::Deferred, |pass| {
            let mut round = |pass: &mut Self| {
                evaluate(pass)?;
                pass.rebase_held_integrals();
                Ok(())
            };
            let Some(rounds) = pass.digital_event_rounds.take() else {
                return round(pass);
            };
            pass.evaluate_rounds(&rounds, round)
        })?;
        // Operand samples are inputs local to the event pass. Keep the
        // settled input lanes in accepted state and in checkpoint images.
        if let Some(rounds) = &self.digital_event_rounds {
            for &(slot, _) in rounds.iter().flatten() {
                pass.context
                    .variables
                    .write_evaluated(slot, self.context.variables[slot]);
            }
        }
        self.merge_event_discontinuity(&pass)?;
        self.context.take_event_pass(
            &mut pass.context,
            self.facts.bound_step_slot,
            &self.facts.runtime_layout(&self.model).integral_slots,
        );
        if self.context.event_lane_stepped && self.timer_may_rearm() {
            self.stage_rearmed_timer_bound(std::iter::empty())?;
        }
        Ok(())
    }

    fn timer_may_rearm(&self) -> bool {
        self.context.analysis_type == 2
            && self.context.periodic_frame.is_none()
            && self.context.evaluation_mode.dynamic_operators_enabled()
            && !self.context.previewing_explicit_events()
            && self.facts.runtime_layout(&self.model).timer_reads_variables
    }

    fn stage_startup_timer_bound(&mut self) -> Result<(), VmError> {
        // At time zero event bodies run in place, without a deferred lane.
        if self.timer_may_rearm()
            && self
                .model
                .event_state_variables
                .iter()
                .zip(self.context.accepted_event_variables())
                .any(|(&slot, &value)| self.context.variables[slot].to_bits() != value.to_bits())
        {
            self.stage_rearmed_timer_bound(std::iter::empty())?;
        }
        Ok(())
    }

    /// A timer body may assign the next time of its own site, or enable
    /// another site that the assignment pass has already visited. Even the
    /// first step after the event can overshoot it. Recompute the schedule
    /// on the outgoing values, suppressing event bodies and task effects.
    /// Only the bound is retained, including on a speculative Newton trial.
    fn stage_rearmed_timer_bound(
        &mut self,
        samples: impl Iterator<Item = (usize, f64)>,
    ) -> Result<(), VmError> {
        let pass = self.event_image(EventImage::TimerSchedule, |pass| {
            pass.context.begin_outgoing_sample();
            for (slot, value) in samples {
                pass.sample_discrete_state(slot, value)?;
            }
            pass.begin_evaluation_with_tasks(pass.context.evaluation_mode, false);
            pass.context.clear_currents();
            Self::run_assignment_pass(
                &mut Vm::new(&mut pass.context),
                &pass.model,
                #[cfg(feature = "native")]
                &pass.native_model,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                &pass.wasm_jit_model,
            )
        })?;
        // This is the complete outgoing schedule. The incoming minimum
        // may have been postponed or disabled by an event at this point.
        self.context.timer_event_bound = pass.context.timer_event_bound;
        Ok(())
    }

    fn merge_event_discontinuity(&mut self, pass: &Self) -> Result<(), VmError> {
        let Some(slot) = self.facts.discontinuity_slot else {
            return Ok(());
        };
        self.validate_discontinuity_state()?;
        pass.validate_discontinuity_state()?;
        let ordinary = self.context.variables[slot] as u8;
        let mut event = pass.context.variables[slot] as u8;
        // A transient hint survives every iteration. An event's Newton hint
        // asks for one additional iteration at this point. Never consume an
        // ordinary Newton request that the left-limit evaluation also made.
        let trial = (self.context.time, self.context.timestep());
        if event & 2 != 0 {
            if self.context.event_newton_retry.replace(trial) == Some(trial) {
                event &= !2;
            }
        } else {
            self.context.event_newton_retry = None;
        }
        self.context
            .variables
            .write_evaluated(slot, f64::from(ordinary | event));
        Ok(())
    }

    /// The accepted point whose analog events moved the event-state lane,
    /// while the interval leaving it is solved
    /// ([`Self::run_deferred_event_pass`]); the step there completes as a D/A
    /// edge does.
    pub fn accepted_event_step(&self) -> Option<f64> {
        self.context.accepted_event_step
    }

    /// Whether a nonnegative `$discontinuity` hint fired during the latest evaluation
    pub fn discontinuity_pending(&self) -> bool {
        matches!(self.discontinuity_flags(), Some(1.0 | 3.0))
    }

    fn validate_discontinuity_state(&self) -> Result<(), VmError> {
        for &slot in &self.model.switch_branch_variables {
            if !matches!(self.context.variables.get(slot), Some(0.0 | 1.0)) {
                return Err(VmError::InvalidNumericResult(
                    "invalid switch-branch source kind".into(),
                ));
            }
        }
        if matches!(
            self.discontinuity_flags(),
            None | Some(0.0 | 1.0 | 2.0 | 3.0)
        ) {
            Ok(())
        } else {
            Err(VmError::InvalidNumericResult(
                "$discontinuity degree must have a finite integer value >= -1".into(),
            ))
        }
    }

    /// Number of native assignment chunks the JIT produced for this model
    #[cfg(feature = "native")]
    pub fn native_chunk_count(&self) -> usize {
        self.native_model.chunk_count()
    }

    /// Native entry-point composition diagnostics.
    #[cfg(feature = "native")]
    pub fn native_plan_stats(&self) -> crate::native::PlanStats {
        self.native_model.plan_stats()
    }

    /// Size of this model's shared immutable native executable image.
    #[cfg(feature = "native")]
    pub fn native_code_size_bytes(&self) -> usize {
        self.native_model.code_size_bytes()
    }

    /// Check if this device is using native compiled code
    #[cfg(not(feature = "native"))]
    pub fn is_using_native(&self) -> bool {
        false
    }

    /// The machine that runs every device of this build. Chosen when the
    /// crate is compiled, by the same gates that choose what a device holds:
    /// the native JIT where the `native` feature is on, the WebAssembly JIT in
    /// a browser build, and the bytecode interpreter otherwise. A device that
    /// cannot run on its build's backend refuses at construction; none falls
    /// back to another.
    pub const RUNTIME_BACKEND: RuntimeBackend = if cfg!(feature = "native") {
        RuntimeBackend::NativeJit
    } else if cfg!(all(feature = "wasm-jit", target_arch = "wasm32")) {
        RuntimeBackend::WasmJit
    } else {
        RuntimeBackend::Interpreter
    };

    /// Whether the module has analog equations for the runtime to evaluate:
    /// a contribution or a branch of its own. A module whose analog half is
    /// empty, such as a purely digital one hosted for its discrete
    /// processes, has none.
    pub fn has_analog_equations(&self) -> bool {
        !self.model.stamp_programs.is_empty() || !self.model.branch_sources.is_empty()
    }

    /// Get the number of terminals
    pub fn num_terminals(&self) -> usize {
        self.model.num_terminals
    }

    /// Bound nodal-prefix IDs occupied by mathematical states or branch currents.
    /// Electrical shunts and voltage clamps must not alter these unknowns.
    pub fn non_electrical_node_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.model
            .internal_state_nodes
            .iter()
            .map(|&index| self.internal_node_indices[index])
            .chain(self.branch_current_indices.iter().copied())
            .filter(|&node| node > 0)
    }

    /// Get the number of internal nodes.
    pub fn num_internal_nodes(&self) -> usize {
        self.num_internal_nodes
    }

    /// Install the module's own name for each internal node.
    ///
    /// Rejected unless the list has exactly one name per internal node, so a
    /// mismatched artifact cannot silently rename part of a device.
    pub fn try_set_internal_node_names(
        &mut self,
        names: std::sync::Arc<[SmolStr]>,
    ) -> Result<(), VmError> {
        if names.len() != self.num_internal_nodes {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "internal-node naming requires exactly {} name(s), got {}",
                self.num_internal_nodes,
                names.len()
            )));
        }
        self.internal_node_names = names;
        Ok(())
    }

    /// The module's declaration names for the internal nodes, or an empty
    /// slice when the host installed none.
    pub fn internal_node_names(&self) -> &[SmolStr] {
        &self.internal_node_names
    }

    /// Each named internal node paired with the circuit node it was bound to.
    ///
    /// Yields nothing when no names were installed: an observable has to be
    /// nameable, and a positional index is not a name.
    pub fn internal_nodes(&self) -> impl Iterator<Item = (&str, usize)> + '_ {
        self.internal_node_names
            .iter()
            .map(SmolStr::as_str)
            .zip(self.internal_node_indices.iter().copied())
    }

    /// Each branch-current unknown the module declared a name for, paired with
    /// the circuit node holding its current. An unnamed source has no name to
    /// publish and is skipped.
    pub fn named_branch_unknowns(&self) -> impl Iterator<Item = (&str, usize)> + '_ {
        self.model
            .branch_sources
            .iter()
            .zip(self.branch_current_indices.iter().copied())
            .filter_map(|(source, node)| {
                source
                    .declared_name
                    .as_ref()
                    .map(|name| (name.as_str(), node))
            })
    }

    /// Get terminal names
    pub fn terminal_names(&self) -> &[SmolStr] {
        &self.model.terminal_names
    }

    /// Get the circuit node for a terminal
    pub fn node_for_terminal(&self, terminal: usize) -> usize {
        self.node_mapping.get(terminal).copied().unwrap_or(0)
    }

    /// Sparse declared limits after instance binding. Ground has no solve row.
    pub fn bound_node_tolerances(
        &self,
    ) -> impl Iterator<Item = (usize, rspice_veriloga_runtime::NatureTolerances)> + '_ {
        self.model
            .node_tolerances
            .iter()
            .filter_map(|&(local, limits)| {
                let node = if local < self.model.num_terminals {
                    self.node_for_terminal(local)
                } else {
                    self.internal_node_indices[local - self.model.num_terminals]
                };
                (node != 0).then_some((node, limits))
            })
    }

    /// A scalar public parameter's effective value, by name or alias, and
    /// whether the instance gave it.
    pub fn parameter_state(&self, name: &str) -> Option<(f64, bool)> {
        let index = self.model.parameter_index(name)?;
        if self.model.parameters[index].is_array {
            return None;
        }
        let value = self.context.parameters.get(index).copied()?;
        Some((value, self.context.is_param_given(index)))
    }

    /// Whether the card connects terminal `terminal`, as `$port_connected`
    /// answers it.
    pub fn port_connected(&self, terminal: usize) -> Option<bool> {
        self.context
            .port_connected
            .get(terminal)
            .map(|connected| *connected != 0)
    }

    /// Set a parameter value by name
    ///
    /// aliasparam names resolve to their target parameter, so setting an
    /// alias is identical to setting the target directly.
    pub fn set_parameter(&mut self, name: &str, value: f64) -> bool {
        match self.try_set_parameter(name, value) {
            Ok(found) => found,
            Err(error) => {
                log::error!(
                    "Verilog-A instance '{}' rejected parameter assignment: {}",
                    self.name,
                    error
                );
                false
            }
        }
    }

    /// Checked parameter assignment. `Ok(false)` means the name is not a
    /// model parameter; malformed values and scalar constraint violations are
    /// errors. Call [`Self::try_resolve_parameter_defaults`] after applying all
    /// instance assignments to validate constraints that reference parameters.
    pub fn try_set_parameter(
        &mut self,
        name: &str,
        value: f64,
    ) -> Result<bool, ParameterValueError> {
        let Some(index) = self.model.parameter_index(name) else {
            return Ok(false);
        };
        self.try_set_parameter_at(index, value)?;
        Ok(true)
    }

    fn try_set_parameter_at(&mut self, i: usize, value: f64) -> Result<(), ParameterValueError> {
        let params = &self.model.parameters;
        if params[i].is_array {
            return Err(ParameterValueError::ArrayRequiresSpecialization {
                parameter: params[i].name.clone(),
            });
        }
        // Cross-parameter constraints are checked after all instance
        // assignments have been applied. Checking them here would make a
        // valid instance depend on the textual order of its assignments.
        let value = if params[i].is_integer && value.is_finite() {
            crate::integer_runtime::real_to_integer(value)
                .map(f64::from)
                .map_err(|_| ParameterValueError::NonInteger {
                    parameter: params[i].name.clone(),
                    value,
                })?
        } else {
            value
        };
        self.validate_parameter_value(i, value, true, false)?;
        self.context.set_param(i, value);
        self.context.mark_param_given(i);
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        {
            // A caller may stamp between an assignment and finalization.
            self.stamp_prefixes = None;
        }
        for filter in &mut self.context.zi_filters {
            filter.invalidate_definition();
        }
        Ok(())
    }

    fn validate_parameter_value(
        &mut self,
        parameter_index: usize,
        value: f64,
        given: bool,
        resolve_dynamic_constraints: bool,
    ) -> Result<(), ParameterValueError> {
        let (setup, model, context) = self.setup();
        let parameter = model.parameters.get(parameter_index).ok_or_else(|| {
            ParameterValueError::InvalidConstraint {
                parameter: "<unknown>".into(),
                detail: format!("parameter index {parameter_index} is out of bounds"),
            }
        })?;
        if !value.is_finite() {
            return Err(ParameterValueError::NonFinite {
                parameter: parameter.name.clone(),
                value,
            });
        }
        if parameter
            .elaboration_given
            .is_some_and(|expected| expected != given)
        {
            return Err(ParameterValueError::RequiresGivenElaboration {
                parameter: parameter.name.clone(),
                given,
            });
        }
        if parameter
            .elaboration_value
            .is_some_and(|expected| expected.to_bits() != value.to_bits())
        {
            return Err(ParameterValueError::RequiresElaboration {
                parameter: parameter.name.clone(),
                value,
            });
        }
        if parameter.is_integer
            && (value.fract() != 0.0 || value < f64::from(i32::MIN) || value > f64::from(i32::MAX))
        {
            return Err(ParameterValueError::NonInteger {
                parameter: parameter.name.clone(),
                value,
            });
        }

        let lower_source_count = usize::from(parameter.min.is_some())
            + usize::from(parameter.min_parameter.is_some())
            + usize::from(parameter.min_program.is_some());
        if lower_source_count > 1 {
            return Err(ParameterValueError::InvalidConstraint {
                parameter: parameter.name.clone(),
                detail: "lower bound has conflicting constant, parameter, or expression sources"
                    .to_string(),
            });
        }
        let upper_source_count = usize::from(parameter.max.is_some())
            + usize::from(parameter.max_parameter.is_some())
            + usize::from(parameter.max_program.is_some());
        if upper_source_count > 1 {
            return Err(ParameterValueError::InvalidConstraint {
                parameter: parameter.name.clone(),
                detail: "upper bound has conflicting constant, parameter, or expression sources"
                    .to_string(),
            });
        }

        let mut evaluate_program = |program: &crate::codegen::BytecodeProgram, label: String| {
            let position = parameter
                .constraint_programs()
                .position(|constraint| std::ptr::eq(constraint, program))
                .expect("the program constrains this parameter");
            let bound = setup
                .value(
                    SetupValue::Constraint {
                        parameter: parameter_index,
                        program: position,
                    },
                    &program.instructions,
                    context,
                )
                .map_err(|error| ParameterValueError::InvalidConstraint {
                    parameter: parameter.name.clone(),
                    detail: format!("{label} evaluation failed: {error}"),
                })?;
            if !bound.is_finite() {
                return Err(ParameterValueError::InvalidConstraint {
                    parameter: parameter.name.clone(),
                    detail: format!("{label} evaluated to non-finite value {bound}"),
                });
            }
            Ok::<_, ParameterValueError>((bound, label))
        };
        let computed_min = if resolve_dynamic_constraints {
            parameter
                .min_program
                .as_ref()
                .map(|program| {
                    evaluate_program(program, "computed lower-bound expression".to_string())
                })
                .transpose()?
        } else {
            None
        };
        let computed_max = if resolve_dynamic_constraints {
            parameter
                .max_program
                .as_ref()
                .map(|program| {
                    evaluate_program(program, "computed upper-bound expression".to_string())
                })
                .transpose()?
        } else {
            None
        };
        let computed_exclusions = if resolve_dynamic_constraints {
            parameter
                .exclude_programs
                .iter()
                .enumerate()
                .map(|(index, program)| {
                    evaluate_program(program, format!("computed exclusion expression {index}"))
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };

        if !parameter.intervals.is_empty() {
            use crate::types::{IntervalMatch, NumericInterval};
            let outcome = NumericInterval::check(&parameter.intervals, value, |program| {
                if resolve_dynamic_constraints {
                    evaluate_program(program, "interval endpoint".into())
                        .map(|(bound, _)| Some(bound))
                } else {
                    Ok(None)
                }
            })?;
            match outcome {
                IntervalMatch::Allowed => {}
                IntervalMatch::Empty(lo, hi) => {
                    return Err(ParameterValueError::InvalidConstraint {
                        parameter: parameter.name.clone(),
                        detail: format!("range is empty for lower bound {lo} and upper bound {hi}"),
                    });
                }
                IntervalMatch::Excluded => {
                    return Err(ParameterValueError::Excluded {
                        parameter: parameter.name.clone(),
                        value,
                    });
                }
                IntervalMatch::Outside => {
                    return Err(ParameterValueError::OutOfRange {
                        parameter: parameter.name.clone(),
                        value,
                        constraint: parameter
                            .intervals
                            .iter()
                            .map(|interval| {
                                interval
                                    .try_map(|program| {
                                        if resolve_dynamic_constraints {
                                            evaluate_program(program, "interval endpoint".into())
                                                .map(|(n, _)| n.to_string())
                                        } else {
                                            Ok("<expression>".into())
                                        }
                                    })
                                    .map(|resolved| resolved.to_string())
                            })
                            .collect::<Result<Vec<_>, _>>()?
                            .join(" "),
                    });
                }
            }
        }

        let dynamic_bound = |index: Option<usize>, label: &str| {
            index
                .map(|index| {
                    let bound_parameter = model.parameters.get(index).ok_or_else(|| {
                        ParameterValueError::InvalidConstraint {
                            parameter: parameter.name.clone(),
                            detail: format!("{label} parameter index {index} is out of bounds"),
                        }
                    })?;
                    let value = context.parameters.get(index).copied().ok_or_else(|| {
                        ParameterValueError::InvalidConstraint {
                            parameter: parameter.name.clone(),
                            detail: format!(
                                "{label} parameter '{}' has no runtime value",
                                bound_parameter.name
                            ),
                        }
                    })?;
                    if !value.is_finite() {
                        return Err(ParameterValueError::InvalidConstraint {
                            parameter: parameter.name.clone(),
                            detail: format!(
                                "{label} parameter '{}' has non-finite value {value}",
                                bound_parameter.name
                            ),
                        });
                    }
                    Ok((value, bound_parameter.name.to_string()))
                })
                .transpose()
        };
        let referenced_min = if resolve_dynamic_constraints {
            dynamic_bound(parameter.min_parameter, "lower-bound")?
        } else {
            None
        };
        let referenced_max = if resolve_dynamic_constraints {
            dynamic_bound(parameter.max_parameter, "upper-bound")?
        } else {
            None
        };
        let dynamic_min = computed_min.or(referenced_min);
        let dynamic_max = computed_max.or(referenced_max);
        let min = dynamic_min
            .as_ref()
            .map(|(value, _)| *value)
            .or(parameter.min);
        let max = dynamic_max
            .as_ref()
            .map(|(value, _)| *value)
            .or(parameter.max);

        if let (Some(min), Some(max)) = (min, max)
            && min >= max
        {
            return Err(ParameterValueError::InvalidConstraint {
                parameter: parameter.name.clone(),
                detail: format!("range is empty for lower bound {min} and upper bound {max}"),
            });
        }

        let below_min = min.is_some_and(|min| {
            if parameter.min_exclusive {
                value <= min
            } else {
                value < min
            }
        });
        let above_max = max.is_some_and(|max| {
            if parameter.max_exclusive {
                value >= max
            } else {
                value > max
            }
        });
        if below_min || above_max {
            let left = if parameter.min_exclusive { '(' } else { '[' };
            let right = if parameter.max_exclusive { ')' } else { ']' };
            let min = dynamic_min.map_or_else(
                || min.map_or_else(|| "-inf".to_string(), |bound| bound.to_string()),
                |(bound, name)| format!("{name}={bound}"),
            );
            let max = dynamic_max.map_or_else(
                || max.map_or_else(|| "inf".to_string(), |bound| bound.to_string()),
                |(bound, name)| format!("{name}={bound}"),
            );
            return Err(ParameterValueError::OutOfRange {
                parameter: parameter.name.clone(),
                value,
                constraint: format!("{left}{min}:{max}{right}"),
            });
        }
        let dynamically_excluded = if resolve_dynamic_constraints {
            parameter
                .exclude_parameters
                .iter()
                .try_fold(false, |excluded, index| {
                    match dynamic_bound(Some(*index), "excluded-value")? {
                        Some((bound, _)) => Ok(excluded || value == bound),
                        None => Err(ParameterValueError::InvalidConstraint {
                            parameter: parameter.name.clone(),
                            detail: "excluded-value reference is missing".to_string(),
                        }),
                    }
                })?
        } else {
            false
        };
        let computed_excluded = computed_exclusions
            .iter()
            .any(|(excluded, _)| value == *excluded);
        if parameter.exclude.contains(&value) || dynamically_excluded || computed_excluded {
            return Err(ParameterValueError::Excluded {
                parameter: parameter.name.clone(),
                value,
            });
        }
        Ok(())
    }

    /// Evaluate dependent parameter defaults for parameters the instance
    /// did not set, in declaration order.
    ///
    /// Must be called after all instance parameters have been applied;
    /// calling it again is harmless (it is idempotent for a fixed set of
    /// given parameters).
    pub fn resolve_parameter_defaults(&mut self) {
        self.try_resolve_parameter_defaults().unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' parameter default resolution failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Checked dependent-parameter default evaluation. A malformed or stale
    /// compiled default program must not become a numeric zero.
    /// Failure preserves the runtime state at entry, including previously
    /// assigned overrides, so callers can correct an override and retry.
    pub fn try_resolve_parameter_defaults(&mut self) -> Result<(), VmError> {
        if Self::collecting_browser_models() {
            return Ok(());
        }
        let previous = self.context.clone();
        if let Err(error) = self.resolve_parameter_defaults_inner() {
            self.context = previous;
            return Err(error);
        }
        Ok(())
    }

    fn resolve_parameter_defaults_inner(&mut self) -> Result<(), VmError> {
        for filter in &mut self.context.zi_filters {
            filter.invalidate_definition();
        }
        for i in 0..self.model.parameters.len() {
            if self.context.is_param_given(i) {
                continue;
            }
            if self.model.parameters[i].default_program.is_none() {
                continue;
            }

            #[cfg(feature = "native")]
            let value = self.run_native_parameter_default(i)?;

            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            let value = self.run_wasm_parameter_default(i)?;

            #[cfg(all(
                not(feature = "native"),
                not(all(feature = "wasm-jit", target_arch = "wasm32"))
            ))]
            let value = {
                let default_program = self.model.parameters[i]
                    .default_program
                    .as_ref()
                    .expect("default program checked above");
                let context = &mut self.context;
                let mut vm = Vm::new(context);
                vm.execute(default_program)?
            };

            self.validate_parameter_value(i, value, false, false)
                .map_err(|error| VmError::ParameterValue(error.to_string()))?;
            self.context.set_param(i, value);
        }

        // A later override can tighten the range of an earlier parameter.
        // Revalidate the complete final vector after every default has been
        // resolved so declaration and instance assignment order cannot hide
        // a cross-parameter violation.
        for i in 0..self.model.parameters.len() {
            let value = self.context.parameters[i];
            self.validate_parameter_value(i, value, self.context.is_param_given(i), true)
                .map_err(|error| VmError::ParameterValue(error.to_string()))?;
        }

        let mut equation_abstols = Vec::new();
        if self
            .model
            .branch_sources
            .iter()
            .any(|source| source.indirect)
        {
            equation_abstols.reserve(self.model.branch_sources.len());
            let (setup, model, context) = self.setup();
            for (index, source) in model.branch_sources.iter().enumerate() {
                let value = if let Some(program) = &source.equation_abstol {
                    let value = setup.value(
                        SetupValue::EquationAbstol(index),
                        &program.instructions,
                        context,
                    )?;
                    if !value.is_finite() || value < 0.0 {
                        return Err(VmError::InvalidRuntimeConfiguration(format!(
                            "indirect equation absolute tolerance must be finite and non-negative, got {value}"
                        )));
                    }
                    value
                } else {
                    0.0
                };
                equation_abstols.push(value);
            }
        }
        let controls = self.resolve_integration_controls()?;
        // Publish the derived configuration tables only after validation.
        self.try_refresh_static_conditions()?;
        self.branch_equation_abstols = std::sync::Arc::new(equation_abstols);
        self.integration_controls = controls;
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        {
            self.stamp_prefixes = vm_prefix::prepare(&self.model, &mut self.context);
        }

        Ok(())
    }

    fn resolve_integration_controls(&mut self) -> Result<Vec<IntegrationControl>, VmError> {
        use crate::canonical_ir::CanonicalStateOperator as Operator;
        if self.model.integration_tolerances.is_empty() {
            return Ok(Vec::new());
        }
        let layout = self.facts.runtime_layout(&self.model);
        let mut previous = None;
        for site in &self.model.integration_tolerances {
            let slot = site.slot;
            let valid = match site.operator {
                Operator::Ddt => self.dynamic_charge_slots.binary_search(&slot).is_ok(),
                Operator::Idt => {
                    layout.integral_slots.binary_search(&slot).is_ok()
                        && layout.idtmod_slots.binary_search(&slot).is_err()
                }
                Operator::IdtMod => layout.idtmod_slots.binary_search(&slot).is_ok(),
                _ => false,
            };
            if !valid || previous.is_some_and(|last| last >= slot) {
                return Err(VmError::InvalidRuntimeConfiguration(format!(
                    "invalid {} tolerance at integration slot {slot}",
                    site.operator.name()
                )));
            }
            previous = Some(slot);
        }
        let (setup, model, context) = self.setup();
        let mut controls = Vec::with_capacity(model.integration_tolerances.len());
        for (index, site) in model.integration_tolerances.iter().enumerate() {
            let abstol = setup.value(
                SetupValue::Operand(index),
                &site.program.instructions,
                context,
            )?;
            if !abstol.is_finite() || abstol <= 0.0 {
                return Err(VmError::InvalidRuntimeConfiguration(format!(
                    "{} tolerance at integration slot {} must be finite and positive, got {abstol}",
                    site.operator.name(),
                    site.slot
                )));
            }
            controls.push(IntegrationControl {
                abstol,
                reset: None,
                history: Default::default(),
            });
        }
        for binding in &self.facts.runtime_layout(&self.model).integral_resets {
            if let Ok(index) = self
                .model
                .integration_tolerances
                .binary_search_by_key(&binding.state, |site| site.slot)
            {
                controls[index].reset = Some(binding.reset);
            }
        }
        for (new, previous) in controls.iter_mut().zip(&self.integration_controls) {
            new.history = previous.history;
        }
        Ok(controls)
    }

    /// Instance-resolved bounds in the same order as the runtime ABI.
    pub fn integration_tolerances(
        &self,
    ) -> impl Iterator<Item = (usize, crate::canonical_ir::CanonicalStateOperator, f64)> + '_ {
        self.model
            .integration_tolerances
            .iter()
            .zip(&self.integration_controls)
            .map(|(site, control)| (site.slot, site.operator, control.abstol))
    }

    #[cfg(feature = "native")]
    fn run_native_parameter_default(&mut self, index: usize) -> Result<f64, VmError> {
        if self.context.variables.len() < self.model.num_variables {
            self.context.variables.resize(self.model.num_variables, 0.0);
        }

        let default_program = self.model.parameters[index]
            .default_program
            .clone()
            .expect("default program checked above");
        let native = std::sync::Arc::clone(&self.native_model);
        let context = &mut self.context;
        let mut vm = Vm::new(context);
        Self::run_value_program(
            &mut vm,
            &default_program,
            native.as_ref(),
            NativeValueEntry::ParameterDefault(index),
        )
    }

    /// Whether this device is built while the browser collects the models a
    /// run asks for, before the worker has installed any: such a device is
    /// discarded, and evaluates nothing
    /// ([`collect_browser_models`](crate::wasm_jit::collect_browser_models)).
    fn collecting_browser_models() -> bool {
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        return crate::wasm_jit::collecting_browser_models();
        #[cfg(not(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32")))]
        false
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_wasm_parameter_default(&mut self, index: usize) -> Result<f64, VmError> {
        if self.context.variables.len() < self.model.num_variables {
            self.context.variables.resize(self.model.num_variables, 0.0);
        }
        self.wasm_jit_model
            .run_entry(
                WasmJitExecutableEntry::ParameterDefault(index),
                &mut self.context,
            )
            .map_err(VmError::WasmJit)
    }

    /// Install the simulator values for the next evaluation. The store admits
    /// only finite values, and missing queries remain explicitly unavailable.
    pub fn set_simulation_parameters(
        &mut self,
        parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
    ) {
        if self.context.simulation_parameters != parameters {
            self.context.simulation_parameters = parameters;
            self.context.analysis_initialized = false;
            self.context.numerical_evaluation_valid = false;
        }
    }

    /// Set simulation temperature in Kelvin
    pub fn set_temperature(&mut self, temp_k: f64) {
        self.try_set_temperature(temp_k).unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' temperature update failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Checked temperature update, including dependent defaults and ranges.
    pub fn try_set_temperature(&mut self, temp_k: f64) -> Result<(), VmError> {
        if self.context.temperature == temp_k {
            return Ok(());
        }
        self.try_update_environment(|context| {
            context.temperature = temp_k;
            Ok(())
        })
    }

    /// Give `$vt` the k/q the run's dialect gives Verilog-A (see
    /// `SpiceDialect::verilog_a_physical_constants`). Set once per instance,
    /// beside its temperature; every route reads it from the context.
    pub fn try_set_thermal_voltage_per_kelvin(
        &mut self,
        thermal_voltage_per_kelvin: f64,
    ) -> Result<(), VmError> {
        if self.context.thermal_voltage_per_kelvin == thermal_voltage_per_kelvin {
            return Ok(());
        }
        self.try_update_environment(|context| {
            context.thermal_voltage_per_kelvin = thermal_voltage_per_kelvin;
            Ok(())
        })
    }

    /// Install the open trial's digital event operands. The owner appends
    /// new rounds by copy-on-write, so identity detects a changed image.
    #[doc(hidden)]
    pub fn set_digital_event_rounds(&mut self, rounds: Option<&DigitalEventRounds>) -> bool {
        let rounds = rounds.filter(|rounds| !rounds.is_empty());
        match (self.digital_event_rounds.as_ref(), rounds) {
            (None, None) => return false,
            (Some(old), Some(new)) if std::sync::Arc::ptr_eq(old, new) => return false,
            _ => {}
        }
        self.digital_event_rounds = rounds.cloned();
        true
    }

    /// Prepare the tentative assignment journal at an Active-region
    /// boundary. Independent timer/cross events wait for the settled bank.
    /// This neither commits histories nor publishes task effects.
    #[doc(hidden)]
    pub fn try_explicit_events(&mut self, solution: &[f64]) -> Result<(), VmError> {
        self.context.preview_explicit_events(true);
        let result = self.try_stamp(solution, |_, _, _| {}, |_, _| {});
        self.context.preview_explicit_events(false);
        result
    }

    /// Extend a preview by the newest Active sample. The caller has checked
    /// that the last evaluation was the preceding prefix in the same trial,
    /// with identical numerical and discrete inputs. A full numerical pass
    /// will still reconstruct its journals from the accepted state.
    #[doc(hidden)]
    pub fn try_append_explicit_event(&mut self, solution: &[f64]) -> Result<bool, VmError> {
        if !self.context.delay_buffers.is_empty() {
            // A delay proposal borrows history through event_image.
            return Ok(false);
        }
        let Some(rounds) = self.digital_event_rounds.clone() else {
            return Ok(false);
        };
        let Some(samples) = rounds.last() else {
            return Ok(false);
        };
        let origin = self.context.accepted_event_variables().to_vec();
        let initial = self.context.analysis_initial_step;
        let end = self.context.analysis_final_step;
        self.context.analysis_initial_step = false;
        self.context.analysis_final_step = false;
        self.context.continue_event_pass();
        let mode =
            crate::vm::VerilogAEvaluationMode::default_for_analysis(self.context.analysis_type);
        let result = StampScratch::with(|scratch| {
            for &(slot, value) in samples {
                self.sample_discrete_state(slot, value)?;
            }
            self.try_stamp_dispatch(scratch, solution, mode)?;
            self.rebase_held_integrals();
            self.validate_discontinuity_state()?;
            Ok(true)
        });
        self.context.analysis_initial_step = initial;
        self.context.analysis_final_step = end;
        self.context.clear_event_continuation();
        self.context.preview_explicit_events(false);
        self.context.restore_event_inputs(origin);
        self.context.numerical_evaluation_valid = false;
        result
    }

    /// Supply a discrete-domain input through its canonical state-variable lane.
    /// The mixed host restores these inputs when rejecting a speculative trial.
    pub fn sample_discrete_state(&mut self, index: usize, value: f64) -> Result<(), VmError> {
        self.context.sample_discrete_state(index, value)
    }

    /// Read an input before opening a speculative mixed trial.
    pub fn discrete_state_value(&self, index: usize) -> Option<f64> {
        let position = self
            .model
            .event_state_variables
            .binary_search(&index)
            .ok()?;
        self.context
            .accepted_event_variables()
            .get(position)
            .copied()
    }

    /// Retain evaluated scalars before a speculative mixed trial. The image
    /// reuses its allocation and shares the immutable compiled model identity.
    pub fn capture_evaluation_state(&self, snapshot: &mut VerilogAEvaluationSnapshot) {
        if snapshot
            .model
            .as_ref()
            .is_none_or(|model| !std::sync::Arc::ptr_eq(model, &self.model))
        {
            snapshot.model = Some(self.model.clone());
        }
        snapshot.variables.clone_from(&self.context.variables);
        snapshot.timer_event_bound = self.context.timer_event_bound;
        snapshot.limiter_active = self.context.limiter_active;
    }

    /// Withdraw an evaluation's candidates and restore the captured scalars.
    /// The snapshot must come from this same immutable model. Solver inputs and
    /// discrete state are restored separately, before calling this method.
    pub fn restore_evaluation_state(
        &mut self,
        snapshot: &VerilogAEvaluationSnapshot,
    ) -> Result<(), VmError> {
        if snapshot
            .model
            .as_ref()
            .is_none_or(|model| !std::sync::Arc::ptr_eq(model, &self.model))
            || snapshot.variables.len() != self.context.variables.len()
        {
            return Err(VmError::InvalidRuntimeConfiguration(
                "evaluation snapshot does not match the compiled model".into(),
            ));
        }
        self.context.discard_trial_candidate();
        self.context.variables.clone_from(&snapshot.variables);
        self.context.timer_event_bound = snapshot.timer_event_bound;
        self.context.limiter_active = snapshot.limiter_active;
        Ok(())
    }

    /// Set simulation time
    pub fn set_time(&mut self, time: f64) {
        self.try_set_time(time).unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' time update failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Checked simulation-time update.
    pub fn try_set_time(&mut self, time: f64) -> Result<(), VmError> {
        self.context.numerical_evaluation_valid = false;
        if !time.is_finite() || time < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "simulation time must be finite and non-negative, got {time}"
            )));
        }
        self.context.time = time;
        Ok(())
    }

    /// Set the transient timestep (0 selects DC semantics for ddt/idt)
    pub fn set_timestep(&mut self, dt: f64) {
        self.try_set_timestep(dt).unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' timestep update failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Checked transient-timestep update.
    pub fn try_set_timestep(&mut self, dt: f64) -> Result<(), VmError> {
        self.context.try_set_timestep(dt)
    }

    /// Install a validated timestep and solver rules, preserving the history
    /// transitions of setting the timestep and then selecting the rules.
    pub fn apply_integration_step(&mut self, step: &crate::vm::PreparedIntegrationStep) {
        self.context.apply_integration_step(step);
    }

    /// State the accepted time at which a discrete value this device's analog
    /// block reads stepped, while the interval leaving it is solved, or
    /// `None`: each `transition` dates an input change that step explains at
    /// that time rather than one interval late. The mixed host states it for
    /// every transient trial.
    pub fn set_transition_input_step_origin(&mut self, origin: Option<f64>) {
        self.context.set_transition_input_step_origin(origin);
    }

    /// The `ddt` records harmonic balance carries as unknowns of its own
    /// because the residual is not `F(x) + dQ(x)/dt` with them in it, or
    /// `None` when no choice of records leaves it so.
    pub fn periodic_derivative_slots(&self) -> Option<&[u32]> {
        self.model.periodic_derivative_slots()
    }

    /// Whether the full model permits the externally weighted F/Q formulation.
    /// False selects ordinary companions without changing the authored equations.
    pub fn one_step_dae_split_safe(&self) -> bool {
        self.one_step_dae_split_safe
    }

    /// Select the transient solver's companion coefficients for analog
    /// integration operators at the current candidate timepoint.
    pub fn set_integration_coefficients(
        &mut self,
        coefficients: crate::vm::IntegrationCoefficients,
    ) {
        self.try_set_integration_coefficients(coefficients)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' integration update failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// The `ddt` slots whose rate the trapezoid has alternate about the
    /// derivative of its charge at the last accepted step.
    ///
    /// The trapezoid keeps such an error for good. It is not the module's to
    /// correct: the rate is a current the circuit's balance was solved with,
    /// and another one alone would leave its nodes with charge from nowhere.
    /// One step of the whole circuit by a rule that takes no rate from the
    /// step before ends it.
    pub fn ringing_ddt_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.dynamic_charge_rotation_scratch
            .iter()
            .zip(self.dynamic_charge_slots.iter())
            .filter(|(rotation, _)| rotation.rings)
            .map(|(_, &slot)| slot)
    }

    /// Pass over every alternating `ddt` rate until an analysis begins. A
    /// test that differences the trapezoid's own map needs this: its moved
    /// starts can alternate where the start itself does not.
    #[doc(hidden)]
    pub fn ignore_ddt_ringing(&mut self) {
        for rotation in &mut self.dynamic_charge_rotation_scratch {
            rotation.ignored = true;
        }
    }

    /// The companion coefficients the instance integrates on: those of its
    /// `ddt` operators, and those of its internal integrals and filters.
    pub fn integration_coefficients(
        &self,
    ) -> (
        crate::vm::IntegrationCoefficients,
        crate::vm::IntegrationCoefficients,
    ) {
        (
            self.context.integration_coefficients(),
            self.context.state_integration_coefficients(),
        )
    }

    /// Checked companion-coefficient update.
    pub fn try_set_integration_coefficients(
        &mut self,
        coefficients: crate::vm::IntegrationCoefficients,
    ) -> Result<(), VmError> {
        self.context.try_set_integration_coefficients(coefficients)
    }

    /// Keep derivative stamps and internal states on their solver-selected
    /// companion rules without losing candidate rollback or OP promotion.
    pub fn try_set_integration_rules(
        &mut self,
        derivative: crate::vm::IntegrationCoefficients,
        state: crate::vm::IntegrationCoefficients,
    ) -> Result<(), VmError> {
        self.context.try_set_integration_rules(derivative, state)
    }

    /// Set the analysis type (0=dc, 1=ac, 2=tran, 3=noise, 4=ic)
    pub fn set_analysis_type(&mut self, analysis: u8) {
        self.try_set_analysis_type(analysis).unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' analysis update failed: {}",
                self.name, self.model.name, err
            )
        });
    }

    /// Checked analysis update for callers that can surface native static
    /// guard refresh failures as diagnostics instead of panicking.
    pub fn try_set_analysis_type(&mut self, analysis: u8) -> Result<(), VmError> {
        if analysis > 4 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "analysis type must be one of 0=dc, 1=ac, 2=tran, 3=noise, or 4=ic, got {analysis}"
            )));
        }
        let evaluation_mode = crate::vm::VerilogAEvaluationMode::default_for_analysis(analysis);
        if self.context.analysis_type == analysis {
            self.context.evaluation_mode = evaluation_mode;
            return Ok(());
        }

        let previous = self.context.clone();
        self.context.analysis_type = analysis;
        self.context.analysis_initialized = false;
        self.context.numerical_evaluation_valid = false;
        self.context.evaluation_mode = evaluation_mode;
        if let Err(error) = self.try_refresh_static_conditions() {
            self.context = previous;
            return Err(error);
        }

        Ok(())
    }

    /// Update the solver phase within an analysis without replaying initializers.
    pub fn try_set_analysis_phase(
        &mut self,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), VmError> {
        if self.context.analysis_phase == phase {
            return Ok(());
        }
        let previous = self.context.clone();
        if matches!(self.context.analysis_type, 1 | 3)
            && self.context.analysis_phase
                == rspice_veriloga_runtime::AnalogAnalysisPhase::Equilibrium
            && phase == rspice_veriloga_runtime::AnalogAnalysisPhase::Point
        {
            self.context.begin_frequency_observations();
        }
        self.context.analysis_phase = phase;
        self.context.numerical_evaluation_valid = false;
        if let Err(error) = self.try_refresh_static_conditions() {
            self.context = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Explicitly begin a fresh analysis on a reusable device instance.
    /// All device-owned dynamic state is reset even when the analysis code is
    /// unchanged from the preceding run. Instance configuration and compiled
    /// filter realizations survive, while each logical Zi site freezes its
    /// analysis-specific constant arguments lazily on first ordered execution.
    pub fn try_begin_analysis(&mut self, analysis: u8) -> Result<(), VmError> {
        self.try_begin_analysis_in_phase(
            analysis,
            rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
        )
    }

    /// Begin a fresh analysis with its solver phase already visible to analog initial.
    pub fn try_begin_analysis_in_phase(
        &mut self,
        analysis: u8,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    ) -> Result<(), VmError> {
        if analysis > 4 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "analysis type must be one of 0=dc, 1=ac, 2=tran, 3=noise, or 4=ic, got {analysis}"
            )));
        }
        let previous = self.context.clone();
        let previous_program_active = self.program_active.clone();
        let previous_branch_active = self.branch_active.clone();
        let result = (|| {
            self.context.analysis_type = analysis;
            self.context.analysis_phase = phase;
            self.context.evaluation_mode =
                crate::vm::VerilogAEvaluationMode::default_for_analysis(analysis);
            self.context.reset_analysis_state();
            self.try_initialize_analysis()?;
            self.try_refresh_static_conditions()
        })();
        if result.is_err() {
            self.context = previous;
            self.program_active = previous_program_active;
            self.branch_active = previous_branch_active;
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            self.sync_fused_program_active();
        } else {
            self.prev_discontinuity = false;
            self.ddt_intervals = [0.0; 2];
            for control in &mut self.integration_controls {
                control.history = Default::default();
            }
            self.dynamic_charge_third_back.fill(0.0);
            self.dynamic_charge_rotation_scratch
                .fill(Default::default());
            self.context.gear_derivatives.clear();
        }
        result
    }

    /// Execute the cold pre-simulation phases before any Newton evaluation.
    /// The numerical entries contain no initializer: each phase is an entry
    /// of its own ([`SetupCode`](setup::SetupCode)).
    pub fn try_initialize_analysis(&mut self) -> Result<(), VmError> {
        if self.context.analysis_initialized {
            return Ok(());
        }
        if !self.facts.has_initialization {
            self.configure_sampled_delays();
            self.context.analysis_initialized = true;
            return Ok(());
        }
        let previous = self.context.clone();
        let result = (|| {
            self.context.begin_initialization();
            // Declaration initializers are not assignment occurrences. An
            // analysis-type switch re-runs them on live storage, where an
            // occurrence counter's initializer would rewind the count the
            // digital side retains; keep the journal out of the declarations
            // and put each counter back at its origin before `analog initial`.
            let (setup, _, context) = self.setup();
            let occurrences = context.analog_occurrences.take();
            let declarations = setup.initialize(
                rspice_veriloga_runtime::AnalogEvaluationPhase::Declarations,
                context,
            );
            if let Some(journal) = &occurrences {
                journal.restore_origins(&mut context.variables);
            }
            context.analog_occurrences = occurrences;
            declarations?;
            setup.initialize(
                rspice_veriloga_runtime::AnalogEvaluationPhase::Initialization,
                context,
            )?;
            context.commit_initialization()?;
            context.time = previous.time;
            self.configure_sampled_delays();
            self.try_refresh_static_conditions()
        })();
        if let Err(error) = result {
            self.context = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Panicking compatibility wrapper for [`Self::try_begin_analysis`].
    pub fn begin_analysis(&mut self, analysis: u8) {
        self.try_begin_analysis(analysis).unwrap_or_else(|error| {
            panic!(
                "Verilog-A device '{}' model '{}' analysis begin failed: {}",
                self.name, self.model.name, error
            )
        });
    }

    /// Mark whether the current evaluation is the first and/or final point
    /// of its analysis. A single-point analysis legitimately sets both.
    pub fn set_analysis_step(&mut self, initial: bool, final_step: bool) {
        self.try_set_analysis_step(initial, final_step)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' analysis-step update failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// Checked analysis-step update for callers that can surface native
    /// static-guard refresh failures as diagnostics.
    pub fn try_set_analysis_step(
        &mut self,
        initial: bool,
        final_step: bool,
    ) -> Result<(), VmError> {
        self.context.numerical_evaluation_valid = false;
        if self.context.analysis_initial_step == initial
            && self.context.analysis_final_step == final_step
        {
            return Ok(());
        }

        let previous = self.context.clone();
        self.context.analysis_initial_step = initial;
        self.context.analysis_final_step = final_step;
        if let Err(error) = self.try_refresh_static_conditions() {
            self.context = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Commit integrator state after an accepted timestep
    pub fn advance_state(&mut self) {
        self.try_advance_state().unwrap_or_else(|error| {
            panic!(
                "Verilog-A device '{}' model '{}' state commit failed: {}",
                self.name, self.model.name, error
            )
        });
    }

    /// Checked accepted-state commit. Sampled filters refuse a commit that
    /// crossed or failed to evaluate a required sample edge.
    pub fn try_advance_state(&mut self) -> Result<(), VmError> {
        // A circuit stages delayed arrivals before its global acceptance
        // barrier. A stand-alone device has no host to do that for it.
        if self.context.numerical_evaluation_valid && self.has_delays() {
            self.stage_delay_arrival(self.context.delay_buffers.len() > 1)?;
        }
        self.validate_advance_state()?;
        self.apply_validated_advance_state();
        Ok(())
    }

    /// Conservatively mark every delay at a source corner before validation.
    /// Circuit hosts with input dependencies use [`Self::stage_delay_corners`].
    pub fn mark_accepted_source_corner(&mut self) {
        if self.context.analysis_type == 2 {
            for buffer in &mut self.context.delay_buffers {
                buffer.declare_candidate_corner();
            }
        }
    }

    /// Whether the module holds an `absdelay`, the one operator the corners
    /// of the circuit's sources matter to
    /// ([`Self::stage_delay_corners`]).
    pub fn has_delays(&self) -> bool {
        !self.context.delay_buffers.is_empty()
    }

    /// Whether the mixed host must supply the settled discrete levels at
    /// acceptance, even if no analog event body ran.
    pub fn needs_settled_discrete_inputs(&self) -> bool {
        self.delay_may_read_discrete() || self.timer_may_rearm()
    }

    /// A direct digital read can arm a timer before the next analog solve.
    pub fn stage_settled_discrete_inputs(
        &mut self,
        samples: impl Iterator<Item = (usize, f64)>,
    ) -> Result<(), VmError> {
        if self.delay_may_read_discrete() {
            self.stage_discrete_delay_steps(samples)
        } else if self.timer_may_rearm() {
            self.stage_rearmed_timer_bound(samples)
        } else {
            Ok(())
        }
    }

    /// During the acceptance barrier the analog equations still hold the
    /// incoming discrete samples. Evaluate once with the final settled samples
    /// on an isolated copy. This captures expressions combining an ordinary
    /// discrete read and a coincident event assignment without advancing either
    /// history or replaying effects into the accepted journals.
    pub fn stage_discrete_delay_steps(
        &mut self,
        samples: impl Iterator<Item = (usize, f64)>,
    ) -> Result<(), VmError> {
        let mut pass = self.event_image(EventImage::Outgoing, |pass| {
            if pass.takes_time_step() && pass.context.periodic_frame.is_none() {
                pass.context.begin_outgoing_sample();
            }
            for (slot, value) in samples {
                pass.sample_discrete_state(slot, value)?;
            }
            pass.try_evaluate_with_task_recording(pass.context.evaluation_mode, false)?;
            pass.rebase_held_integrals();
            Ok(())
        })?;
        if pass.context.samples_landing() {
            if self.timer_may_rearm() {
                self.context.timer_event_bound = pass.context.timer_event_bound;
            }
            self.context.take_event_companions(
                &mut pass.context,
                &self.facts.runtime_layout(&self.model).integral_slots,
            );
        }
        Ok(())
    }

    /// Isolate effects, but lend the read-only accepted delay history to
    /// the event pass. Only one proposal per site needs saving, irrespective
    /// of the delay horizon. Restore all proposals before propagating errors.
    fn event_image(
        &mut self,
        image: EventImage,
        evaluate: impl FnOnce(&mut Self) -> Result<(), VmError>,
    ) -> Result<Self, VmError> {
        let buffers = std::mem::take(&mut self.context.delay_buffers);
        let mut pass = self.clone();
        pass.context.delay_buffers = buffers;
        pass.context.start_event_pass();
        let proposals = pass
            .context
            .delay_buffers
            .iter_mut()
            .map(|buffer| buffer.begin_event_probe(image != EventImage::Deferred))
            .collect::<Vec<_>>();
        let mut result = evaluate(&mut pass);
        self.context.delay_buffers = std::mem::take(&mut pass.context.delay_buffers);
        for (index, (buffer, proposal)) in self
            .context
            .delay_buffers
            .iter_mut()
            .zip(proposals)
            .enumerate()
        {
            let right = buffer.end_event_probe(proposal);
            if image != EventImage::TimerSchedule
                && result.is_ok()
                && let Some(value) = right
            {
                result = buffer.declare_candidate_step(value).map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!(
                        "delay {index} event at the accepted point failed: {error}"
                    ))
                });
            }
        }
        result?;
        Ok(pass)
    }

    /// A sampled hold can have unity gain at every frequency. Noise through
    /// such a path still needs a clock in transient analysis.
    pub fn has_sampled_filters(&self) -> bool {
        !self.context.zi_filters.is_empty()
    }

    /// Whether analog timer sites need to see the solver's step floor.
    pub fn has_timers(&self) -> bool {
        self.facts.runtime_layout(&self.model).max_timer.is_some()
    }

    /// Whether a threshold monitor can request a new analog solve.
    pub fn has_cross_detectors(&self) -> bool {
        !self.context.cross_detectors.is_empty()
    }

    /// Publish the solver's minimum step to clocks, detectors and sampled filters.
    pub fn set_analog_step_floor(&mut self, floor: f64) {
        self.context.timer_firings.step_floor = floor;
        let crossing_floor = floor.max(rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR);
        for detector in &mut self.context.cross_detectors {
            detector.set_analog_step_floor(crossing_floor);
        }
        for filter in &mut self.context.zi_filters {
            filter.set_analog_step_floor(floor);
        }
    }

    /// Configure a disposable copy to measure its noise at an operating point,
    /// where every operator with history has settled.
    /// Time zero may still have speculative samples when the engine measures
    /// its initial gains. The probe uses the frozen coefficients only. Its
    /// gain replays cannot retain a candidate owned by the live solver.
    pub fn try_prepare_transient_noise_probe(&mut self) -> Result<(), VmError> {
        for filter in &mut self.context.zi_filters {
            filter.reset_analysis();
        }
        self.try_set_analysis_type(3)
    }

    /// Configure a disposable copy to measure its noise at the transient point
    /// it last accepted. Every operator with history reads the output it has
    /// reached there: a `transition` part of the way along its ramp, a `slew`
    /// still catching up, an `absdelay`'s delayed input. Reading one advances
    /// nothing, so a measurement can be repeated, and the running device never
    /// sees it.
    pub fn try_prepare_accepted_noise_probe(&mut self) -> Result<(), VmError> {
        self.noise_mode = crate::vm::VerilogAEvaluationMode::StaticDaeProbe;
        self.try_set_analysis_type(3)
    }

    /// Validate an accepted-state commit without mutating this instance.
    pub fn validate_advance_state(&self) -> Result<(), VmError> {
        self.validate_initialization_ready()?;
        self.validate_discontinuity_state()?;
        self.context
            .validate_acceptance(self.delay_inputs.is_some())
    }

    /// Whether this instance still needs declaration or analog initialization.
    /// Restoring accepted state also completes this phase.
    pub fn initialization_pending(&self) -> bool {
        self.facts.has_initialization && !self.context.analysis_initialized
    }

    fn validate_initialization_ready(&self) -> Result<(), VmError> {
        if self.initialization_pending() {
            return Err(VmError::InvalidNumericResult(
                "analog initialization has not completed".into(),
            ));
        }
        Ok(())
    }

    /// Resolve the integration-state slots this instance's `ddt` operands own.
    ///
    /// The slot a state instruction addresses is the bytecode half of the
    /// state vocabulary, and `CanonicalStateOperator::Ddt` is what answers it
    /// for this family. Slot numbering is per canonical *site* and identical
    /// for the interpreter and every JIT — `codegen::state_renumbering` runs on
    /// every compiled model regardless of which runtime executes it — so this
    /// list is the same on all four routes.
    fn resolve_dynamic_charge_slots(&mut self) {
        use crate::canonical_ir::state::CanonicalStateOperator;

        let mut slots = Vec::new();
        // Use the same recovered solver slope as AC. Even a model with
        // only integrators can have an unrepresentable intermediate slope
        // in the shared prelude despite having no direct charge.
        self.needs_reactive_replay = self.model.row_charges.is_none()
            && crate::ir::cut_scale_slot(&self.model.variable_names).is_some();
        Self::for_each_bytecode_program(&self.model, true, &mut |program, assigned| {
            let mut seen_derivative = false;
            for instruction in &program.instructions {
                // `DdtDerivativeState` addresses the same record as its
                // primal site, so the dedup below keeps one entry for both.
                if let Some(slot) = CanonicalStateOperator::Ddt.bytecode_slot(instruction) {
                    slots.push(slot);
                }
                // The row integration rewrite can move a guarded assignment's
                // operator to its stamp and leave a marker at the original site.
                if matches!(
                    instruction,
                    Instruction::DdtDerivativeState(_) | Instruction::RowIntegratedDdtDerivative
                ) {
                    self.needs_reactive_replay |= assigned || seen_derivative;
                    seen_derivative = true;
                }
            }
        });

        slots.sort_unstable();
        slots.dedup();
        // The contributions that integrate their own charge come last, in
        // lane order: the truncation walk reads them summed onto their rows.
        if let Some(plan) = self.model.row_charges.as_ref() {
            let lanes: Vec<usize> = (0..plan.lane_count())
                .map(|lane| plan.lane_slot(lane))
                .collect();
            slots.retain(|slot| !lanes.contains(slot) && !plan.observation_only(*slot));
            slots.extend(lanes);
        }
        self.dynamic_charge_third_back = vec![0.0; slots.len()];
        self.dynamic_charge_rotation_scratch = vec![DynamicChargeRotation::default(); slots.len()];
        self.dynamic_charge_slots = std::sync::Arc::new(slots);
    }

    /// Visit every bytecode program a compiled model can execute.
    ///
    /// One walk answers both questions asked of the compiled program's state
    /// vocabulary: which slots a `ddt` owns, and which non-rational operators
    /// the analog body uses. `include_noise` is what separates them. A state
    /// record inside the noise specialization still has to rotate on an
    /// accepted step, so the charge walk takes it; nothing in it reaches a
    /// small-signal descriptor, so the operator scan does not. The callback
    /// flag identifies the ordinary assignment pass.
    fn for_each_bytecode_program(
        model: &CompiledModel,
        include_noise: bool,
        scan_program: &mut impl FnMut(&crate::codegen::BytecodeProgram, bool),
    ) {
        fn scan_steps(
            steps: &[AssignmentStep],
            scan_program: &mut impl FnMut(&crate::codegen::BytecodeProgram),
        ) {
            for step in steps {
                match step {
                    AssignmentStep::Initialization { body, .. } => scan_steps(body, scan_program),
                    AssignmentStep::Task(task) => task.expressions().for_each(&mut *scan_program),
                    AssignmentStep::Assign(assignment) => scan_program(&assignment.program),
                    AssignmentStep::AssignIndexed { index, value, .. } => {
                        scan_program(index);
                        scan_program(value);
                    }
                    AssignmentStep::Loop { condition, body } => {
                        scan_program(condition);
                        scan_steps(body, scan_program);
                    }
                }
            }
        }

        scan_steps(&model.assignment_steps, &mut |program| {
            scan_program(program, true)
        });
        let mut scan_program =
            |program: &crate::codegen::BytecodeProgram| scan_program(program, false);
        if include_noise {
            scan_steps(&model.noise_assignment_steps, &mut scan_program);
        }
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
    }

    /// The analog operators other than `ddt` that give this instance's
    /// small-signal response internal state, named as they are spelled in a
    /// source file.
    ///
    /// A pole-zero descriptor must export every such state as an explicit
    /// finite state of a rational `G + sC` pencil.
    /// [`Self::try_small_signal_descriptor`] does that for `laplace_*` and
    /// `idt`; [`Self::small_signal_descriptor_blockers`] filters this list to
    /// the three requiring additional checks. `absdelay` is a transport delay, whose
    /// `exp(-s*td)` has no rational form at all; `zi_*` is a sampled-data
    /// filter, rational in `z = exp(s*T)` and not in `s`. An `idtmod` permits
    /// a local descriptor on a stationary open branch only. `ddt` is
    /// deliberately absent: its charge derivative *is* the descriptor's `C`
    /// contribution.
    ///
    /// Read off the same bytecode state vocabulary as the charge-slot walk, so
    /// the answer is identical on the interpreter and on every JIT —
    /// `codegen::state_renumbering` runs on every compiled model regardless of
    /// which runtime executes it.
    pub fn non_rational_analog_operators(&self) -> Vec<&'static str> {
        use crate::canonical_ir::state::CanonicalStateOperator as Operator;

        const NON_RATIONAL: [Operator; 5] = [
            Operator::Absdelay,
            Operator::Laplace,
            Operator::Zi,
            Operator::Idt,
            Operator::IdtMod,
        ];

        NON_RATIONAL
            .into_iter()
            .zip(self.analog_operators_present(NON_RATIONAL))
            .filter(|(_, present)| *present)
            .map(|(operator, _)| operator.name())
            .collect()
    }

    /// The analog operators that can keep this instance from an exact
    /// small-signal descriptor: `"absdelay"`, `"zi_*"` and `"idtmod"`, each
    /// listed, in that order, when the analog body uses it.
    ///
    /// This structural list includes `idtmod` even when the operating point
    /// later proves stationary and strictly inside the wrap interval. Like
    /// [`Self::non_rational_analog_operators`], it is identical on every route.
    pub fn small_signal_descriptor_blockers(&self) -> Vec<&'static str> {
        use crate::canonical_ir::state::CanonicalStateOperator as Operator;

        const BLOCKERS: [(Operator, &str); 3] = [
            (Operator::Absdelay, crate::vm::ABSDELAY),
            (Operator::Zi, crate::vm::ZI),
            (Operator::IdtMod, crate::vm::IDTMOD),
        ];

        BLOCKERS
            .into_iter()
            .zip(self.analog_operators_present(BLOCKERS.map(|(operator, _)| operator)))
            .filter(|(_, present)| *present)
            .map(|((_, name), _)| name)
            .collect()
    }

    /// Every analog operator with state the analog body uses, and whether it
    /// reads `$abstime`, by the name the module writes: `"ddt"`, `"idt"`,
    /// `"idtmod"`, `"transition"`, `"slew"`, `"absdelay"`, `"laplace_*"`,
    /// `"zi_*"`, `"cross"`, `"last_crossing"`, `"above"`, `"timer"` and
    /// `"$abstime"`, each once, in that order.
    ///
    /// A periodic analysis decides from this which operators it can carry.
    /// Like [`Self::non_rational_analog_operators`], the answer is read off the
    /// bytecode and is identical on every route.
    pub fn analog_operator_inventory(&self) -> Vec<&'static str> {
        use crate::canonical_ir::state::CanonicalStateOperator as Operator;

        const NAMES: [&str; 13] = [
            "ddt",
            "idt",
            "idtmod",
            "transition",
            "slew",
            "absdelay",
            "laplace_*",
            "zi_*",
            "cross",
            "last_crossing",
            "above",
            "timer",
            "$abstime",
        ];
        const OPERATORS: [(Operator, usize); 11] = [
            (Operator::Ddt, 0),
            (Operator::Idt, 1),
            (Operator::IdtMod, 2),
            (Operator::Transition, 3),
            (Operator::Slew, 4),
            (Operator::Absdelay, 5),
            (Operator::Laplace, 6),
            (Operator::Zi, 7),
            (Operator::Cross, 8),
            (Operator::Above, 10),
            (Operator::Timer, 11),
        ];

        let mut seen = [false; NAMES.len()];
        let mut families = [false; Operator::ALL.len()];
        Self::for_each_bytecode_program(&self.model, false, &mut |program, _| {
            for instruction in &program.instructions {
                match instruction {
                    Instruction::LastCrossingState(_) => seen[9] = true,
                    Instruction::PushTime => seen[12] = true,
                    _ => {
                        if let Some((kind, _)) = Operator::bytecode_state(instruction) {
                            families[kind.index()] = true;
                        }
                    }
                }
            }
        });
        for (operator, index) in OPERATORS {
            seen[index] = families[operator.index()];
        }
        NAMES
            .into_iter()
            .zip(seen)
            .filter(|(_, present)| *present)
            .map(|(name, _)| name)
            .collect()
    }

    /// The `idt`, `idtmod`, `laplace_*`, `zi_*` and `absdelay` sites of the analog
    /// body, and its `ddt` sites that are not the derivative of a charge it
    /// contributes
    /// (see [`crate::codegen::CompiledModel::periodic_derivative_slots`]),
    /// each once, in family and slot order: the operators with state a
    /// periodic solver carries as unknowns of its own (see
    /// [`Self::try_install_periodic_operator_frame`]).
    pub fn periodic_operator_sites(&self) -> Vec<crate::vm::PeriodicOperatorSite> {
        Self::periodic_operator_sites_of(&self.model)
    }

    /// [`Self::periodic_operator_sites`] of any instance of `model`.
    pub(crate) fn periodic_operator_sites_of(
        model: &CompiledModel,
    ) -> Vec<crate::vm::PeriodicOperatorSite> {
        use crate::vm::{PeriodicOperatorKind as Kind, PeriodicOperatorSite as Site};

        let carried = model.periodic_derivative_slots().unwrap_or_default();
        let mut sites = std::collections::BTreeSet::new();
        Self::for_each_bytecode_program(model, false, &mut |program, _| {
            for instruction in &program.instructions {
                let (kind, slot) = match instruction {
                    Instruction::IdtState(slot) | Instruction::IdtDerivativeState(slot) => {
                        (Kind::Integral, *slot)
                    }
                    Instruction::IdtModState(slot) | Instruction::IdtModDerivativeState(slot) => {
                        (Kind::WrappedIntegral, *slot)
                    }
                    Instruction::LaplaceState(filter)
                    | Instruction::LaplaceStateDerivative(filter) => (Kind::Laplace, *filter),
                    Instruction::ZiState(layout) | Instruction::ZiStateDerivative(layout) => {
                        (Kind::Sampled, layout.filter_id)
                    }
                    Instruction::AbsDelayState(buffer)
                    | Instruction::AbsDelayStateMax(buffer)
                    | Instruction::AbsDelayStateDerivative(buffer)
                    | Instruction::AbsDelayStateDerivativeMax(buffer)
                    | Instruction::AbsDelayStateMixedDerivative(buffer)
                    | Instruction::AbsDelayStateMixedDerivativeMax(buffer) => {
                        (Kind::Delay, *buffer)
                    }
                    Instruction::DdtState(slot) | Instruction::DdtDerivativeState(slot)
                        if u32::try_from(*slot).is_ok_and(|slot| carried.contains(&slot)) =>
                    {
                        (Kind::Derivative, *slot)
                    }
                    _ => continue,
                };
                sites.insert(Site { kind, slot });
            }
        });
        sites.into_iter().collect()
    }

    /// Each `idtmod` integration slot, with the modulus and offset it wraps
    /// at when every site integrating into the slot computes both from
    /// constants and parameters alone and the sites agree; `None` for a slot
    /// whose modulus or offset reads anything else (a variable, a probe,
    /// time), which an analysis may move.
    pub fn idtmod_wraps(&self) -> Vec<(usize, Option<(f64, f64)>)> {
        let mut wraps = std::collections::BTreeMap::new();
        let mut context = self.context.clone();
        context.record_task_effects = false;
        let setup = self.setup_code();
        setup::for_each_operand_site(&self.model, &mut |site| {
            let Instruction::IdtModState(slot) = site.instruction else {
                return;
            };
            let mut value = |operand: Option<(usize, &[Instruction])>| {
                let (place, program) = operand?;
                setup
                    .value(SetupValue::Operand(place), program, &mut context)
                    .ok()
                    .filter(|value| value.is_finite())
            };
            let [modulus, offset] = site.operands;
            let wrap = value(modulus).and_then(|modulus| Some((modulus, value(offset)?)));
            wraps
                .entry(*slot)
                .and_modify(|kept: &mut Option<(f64, f64)>| {
                    if *kept != wrap {
                        *kept = None;
                    }
                })
                .or_insert(wrap);
        });
        wraps.into_iter().collect()
    }

    /// How far the `idtmod` integral in `slot` has moved from `start` since
    /// its origin was last reset, as the last accepted point left it: the
    /// translation of whole moduli the origin keeps plus the wrapped value,
    /// less `start`, rounded once. `None` for a slot that is not an
    /// `idtmod`'s or not yet integrated.
    pub fn idtmod_unwrapped(&self, slot: usize, start: f64) -> Option<f64> {
        let origin = self.context.idtmod_origins.get(&slot)?;
        if !self.context.state_initialized.get(slot).copied()? {
            return None;
        }
        let value = *self.context.state_values_prev.get(slot)?;
        origin.accepted.unwrapped_advance(value, start).ok()
    }

    /// The analog operators with state the module's noise depends on, and
    /// how, by the record each owns.
    pub fn noise_operators(&self) -> &[crate::codegen::NoiseOperatorSite] {
        &self.model.noise_operators
    }

    /// Whether the power or the gain of the module's noise can change while
    /// every node of the circuit stands still, as one that reads a filter, the
    /// time or an event-controlled variable can.
    pub fn noise_moves_at_fixed_bias(&self) -> bool {
        self.model.noise_moves_at_fixed_bias
    }

    /// Evaluate `sites` at supplied outputs from now on.
    ///
    /// While the frame is installed, each listed site of every stamp of this
    /// instance yields the output [`Self::set_periodic_operator_outputs`]
    /// supplied, records its input, and leaves its own state untouched. An
    /// instance with compiled code runs it, and only a build without a
    /// compiled backend interprets the stamps; see
    /// [`crate::vm::PeriodicOperatorRecord`]. Refuses a site that is neither
    /// one of [`Self::periodic_operator_sites`] nor one the noise depends on.
    pub fn try_install_periodic_operator_frame(
        &mut self,
        sites: &[crate::vm::PeriodicOperatorSite],
    ) -> Result<(), VmError> {
        let used = self.periodic_operator_sites();
        let noise: Vec<_> = self
            .model
            .noise_operators
            .iter()
            .filter_map(crate::codegen::NoiseOperatorSite::periodic_site)
            .collect();
        if let Some(site) = sites
            .iter()
            .find(|site| !used.contains(site) && !noise.contains(site))
        {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "periodic operator site {site:?} is not used by module '{}'",
                self.model.name
            )));
        }
        #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
        self.refuse_periodic_frame_defect()?;
        let frame = crate::vm::PeriodicOperatorFrame::new(sites.into());
        self.context.periodic_frame = Some(Box::new(frame));
        Ok(())
    }

    /// [`Self::try_install_periodic_operator_frame`] to measure the noise of
    /// this instance under: `solved` are the operators whose equations the
    /// analysis solves, and `supplied` those whose output it only supplies.
    ///
    /// What a noise process adds to the input of a `solved` one is given in
    /// [`EvaluatedNoiseProcess::operator_inputs`], by its place in `solved`,
    /// and no gain goes through it.
    pub fn try_install_periodic_noise_frame(
        &mut self,
        solved: &[crate::vm::PeriodicOperatorSite],
        supplied: &[crate::vm::PeriodicOperatorSite],
    ) -> Result<(), VmError> {
        self.try_install_periodic_operator_frame(&[solved, supplied].concat())?;
        if let Some(frame) = self.context.periodic_frame.as_deref_mut() {
            frame.solve_first(solved.len());
        }
        Ok(())
    }

    /// The operator derivative, if any, the instance's compiled code
    /// evaluates without the column a periodic frame needs.
    #[cfg(feature = "native")]
    fn periodic_frame_defect(&self) -> Option<crate::jit::model_plan::PeriodicFrameDefect> {
        self.native_model.periodic_frame_defect()
    }

    /// See the native build's.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn periodic_frame_defect(&self) -> Option<crate::jit::model_plan::PeriodicFrameDefect> {
        self.wasm_jit_model.periodic_frame_defect()
    }

    /// Refuse a periodic frame over compiled code that would leave one of
    /// the frame's derivatives out of its record, and so out of the periodic
    /// solver's Jacobian. Every other analysis installs no frame and runs
    /// the module as compiled.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn refuse_periodic_frame_defect(&self) -> Result<(), VmError> {
        let Some(defect) = self.periodic_frame_defect() else {
            return Ok(());
        };
        Err(VmError::InvalidRuntimeConfiguration(format!(
            "Verilog-A module '{}' cannot run in a periodic analysis, because its compiled code \
             differentiates its {} operator (state slot {}) without the column the periodic \
             solver needs. This is a defect in the RSpice compiler; please report it.",
            self.model.name,
            defect.operator.verilog_name(),
            defect.slot
        )))
    }

    /// Whether a program runs on the interpreter under a frame: only on the
    /// frame oracle's interpreted twin.
    #[cfg(feature = "frame-oracle")]
    fn interprets_periodic_frame(context: &VmContext) -> bool {
        context
            .periodic_frame
            .as_deref()
            .is_some_and(crate::vm::PeriodicOperatorFrame::interpreted)
    }

    /// Supply each framed site's output for the next stamp, the site whose
    /// output tangent is one in it (`None`: every tangent is zero), and clear
    /// the record. Does nothing without a frame.
    pub fn set_periodic_operator_outputs(&mut self, outputs: &[f64], seed: Option<usize>) {
        if let Some(frame) = self.context.periodic_frame.as_deref_mut() {
            frame.prepare(outputs, seed);
        }
    }

    /// Whether the framed `idtmod` sites wrap their supplied integrals (the
    /// default) or push them as supplied, to read the module on either side
    /// of a wrap. Does nothing without a frame.
    pub fn set_periodic_operator_wrapping(&mut self, wraps: bool) {
        if let Some(frame) = self.context.periodic_frame.as_deref_mut() {
            frame.set_wrapping(wraps);
        }
    }

    /// Start a transient at phase zero of a solved periodic orbit.
    ///
    /// The caller prepares a fresh transient timepoint at zero with inactive
    /// integration coefficients. Each carried operator in periodic_operator_sites
    /// order receives its supplied value during the stamp, so a downstream
    /// charge sees the actual carrier output even for nested sites. Retain
    /// the charge of a derivative or the output of an integral and their
    /// corresponding rates as a single accepted point. A one-pole
    /// realization exposes its state through the output minus feedthrough.
    pub fn try_seed_periodic_origin(
        &mut self,
        solution: &[f64],
        outputs: &[f64],
    ) -> Result<(), VmError> {
        use crate::vm::PeriodicOperatorKind as Kind;
        let sites = self.periodic_operator_sites();
        if outputs.len() != sites.len()
            || outputs.iter().any(|value| !value.is_finite())
            || self.context.analysis_type != 2
            || self.context.time != 0.0
            || self.context.integration_coefficients().active
            || self.context.state_integration_coefficients().active
            || self.context.periodic_frame.is_some()
            || sites
                .iter()
                .any(|site| !matches!(site.kind, Kind::Integral | Kind::Derivative | Kind::Laplace))
        {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "invalid transient origin or unsupported periodic operator history in '{}'",
                self.name
            )));
        }
        let mut staged = self.clone();
        if !sites.is_empty() {
            staged.try_install_periodic_operator_frame(&sites)?;
            staged.set_periodic_operator_outputs(outputs, None);
        }
        staged.try_stamp(solution, |_, _, _| {}, |_, _| {})?;
        let ctx = &mut staged.context;
        if let Some(frame) = ctx.periodic_frame.take() {
            for ((site, input), &output) in sites.iter().zip(&frame.record.inputs).zip(outputs) {
                let Some(input) = input.filter(|input| input.is_finite()) else {
                    return Err(VmError::InvalidNumericResult(format!(
                        "missing periodic input for {site:?} in '{}'",
                        self.name
                    )));
                };
                if site.kind == Kind::Laplace {
                    let failure = |why: String| {
                        VmError::InvalidRuntimeConfiguration(format!(
                            "cannot restore periodic filter {site:?} in '{}': {why}",
                            self.name
                        ))
                    };
                    let filter = ctx
                        .laplace_filters
                        .get_mut(site.slot)
                        .ok_or_else(|| failure("missing filter".into()))?;
                    let model = filter.realization().map_err(|e| failure(e.to_string()))?;
                    if model.a.is_empty() {
                        continue;
                    }
                    if model.a.len() != 1 || model.c[0] == 0. {
                        return Err(failure("expected one observable filter state".into()));
                    }
                    let x = (-model.d).mul_add(input, output) / model.c[0];
                    let dx = model.a[0][0].mul_add(x, model.b[0] * input);
                    let state = crate::laplace::LaplaceCheckpoint {
                        state: vec![x],
                        older_state: vec![x],
                        derivative: vec![dx],
                    };
                    filter
                        .validate_checkpoint(&state)
                        .map_err(|e| failure(e.to_string()))?;
                    filter.restore_checkpoint(&state);
                    continue;
                }
                let (value, rate) = if site.kind == Kind::Integral {
                    (output, input)
                } else {
                    (input, output)
                };
                let slot = site.slot;
                if slot >= ctx.state_values.len() {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "missing integration slot for {site:?} in '{}'",
                        self.name
                    )));
                }
                ctx.state_values[slot] = value;
                ctx.state_derivatives[slot] = rate;
                ctx.state_older_candidate[slot] = value;
                ctx.state_candidate_valid[slot] = crate::vm::INTEGRATION_CANDIDATE_VALID;
            }
        }
        staged.try_advance_state()?;
        *self = staged;
        Ok(())
    }

    /// What the last stamp under the frame saw, or `None` without a frame.
    pub fn periodic_operator_record(&self) -> Option<&crate::vm::PeriodicOperatorRecord> {
        self.context
            .periodic_frame
            .as_deref()
            .map(|frame| &frame.record)
    }

    /// The 0-based matrix row or column of a derivative axis, or `None` for
    /// ground.
    pub fn periodic_operator_axis_index(
        &self,
        axis: crate::vm::PeriodicOperatorAxis,
    ) -> Option<usize> {
        let axis = match axis {
            crate::vm::PeriodicOperatorAxis::Node(node) => crate::vm::Axis::Node(node),
            crate::vm::PeriodicOperatorAxis::Branch(branch) => crate::vm::Axis::Branch(branch),
        };
        self.axis_index(axis)
    }

    /// The matrix column of a derivative axis, or `None` for ground and for
    /// axes outside the circuit.
    fn axis_index(&self, axis: crate::vm::Axis) -> Option<usize> {
        let index = match axis {
            crate::vm::Axis::Node(node) if node == crate::expr_converter::GROUND_NODE => {
                return None;
            }
            crate::vm::Axis::Node(node) if node < self.model.num_terminals => {
                StampIndex::Terminal(node)
            }
            crate::vm::Axis::Node(node) => StampIndex::Internal(node - self.model.num_terminals),
            crate::vm::Axis::Branch(ordinal) => StampIndex::Branch(ordinal),
            crate::vm::Axis::Noise(_) => return None,
        };
        Self::index_to_node(
            &index,
            &self.node_mapping,
            &self.internal_node_indices,
            &self.branch_current_indices,
        )
    }

    /// The realization of Laplace filter `filter`, whose transfer harmonic
    /// balance applies at each harmonic.
    pub fn laplace_filter(&self, filter: usize) -> Option<&crate::laplace::StateSpaceFilter> {
        self.context.laplace_filters.get(filter)
    }

    /// `zi_*` filter `filter`, whose definition is fixed once the module has
    /// run it.
    pub fn zi_filter(&self, filter: usize) -> Option<&crate::zfilter::ZiFilter> {
        self.context.zi_filters.get(filter)
    }

    /// The sampling period and the first sampling instant of each `zi_*`
    /// filter the module runs, by its slot, in a circuit of `unknowns`
    /// unknowns. Constants and parameters alone
    /// give them (LRM 4.5.12), so one evaluation at rest does.
    pub fn sampling_clocks(&self, unknowns: usize) -> Vec<(usize, f64, f64)> {
        let clocks = |filters: &[crate::zfilter::ZiFilter]| {
            filters
                .iter()
                .enumerate()
                .filter(|(_, filter)| filter.definition_is_frozen())
                .map(|(slot, filter)| {
                    let (_, _, period, first) = filter.definition();
                    (slot, period, first)
                })
                .collect::<Vec<_>>()
        };
        let known = clocks(&self.context.zi_filters);
        if known.len() == self.context.zi_filters.len() {
            return known;
        }
        let mut probe = self.clone();
        probe.context.record_task_effects = false;
        // A module that has no value at rest may still have run its filters.
        let rest = vec![0.0; unknowns];
        let _ = probe.try_stamp(&rest, |_, _, _| {}, |_, _| {});
        clocks(&probe.context.zi_filters)
    }

    /// Resolve each explicit control once, after state renumbering and
    /// row-charge integration. A coupled output owns one private row and
    /// its only derivative is the derivative of the last state.
    pub fn laplace_error_control_slots(&self) -> impl Iterator<Item = LaplaceControlSlot> + '_ {
        let local =
            self.context
                .laplace_filters
                .iter()
                .enumerate()
                .filter_map(|(index, filter)| {
                    filter
                        .output_abstol()
                        .map(|_| LaplaceControlSlot::Filter(index))
                });
        let coupled =
            self.model
                .coupled_laplace_tolerances
                .iter()
                .filter_map(|&(node, abstol)| {
                    let row = self.model.stamp_programs.iter().find(|stamp| {
                        matches!(stamp.stamp_locations.first().map(|entry| &entry.row),
                    Some(StampIndex::Internal(index)) if *index == node)
                    })?;
                    row.value_program.instructions.iter().find_map(
                        |instruction| match instruction {
                            Instruction::DdtState(index) => Some(LaplaceControlSlot::Coupled {
                                index: *index,
                                abstol,
                            }),
                            _ => None,
                        },
                    )
                });
        local.chain(coupled)
    }

    /// Step bound from the companion rule that produced the candidate: the one
    /// the instance holds, or the one `solved` kept before it was withdrawn.
    pub fn laplace_truncation_limit(
        &self,
        solved: Option<&SolvedStep>,
        slot: LaplaceControlSlot,
        dt: f64,
        previous_dt: f64,
        reltol: f64,
    ) -> Option<f64> {
        let ctx = &self.context;
        match slot {
            LaplaceControlSlot::Filter(index) => {
                let filter = self.laplace_filter(index)?;
                let Some(solved) = solved else {
                    return filter.truncation_limit(
                        ctx.state_integration_coefficients(),
                        dt,
                        previous_dt,
                        reltol,
                    );
                };
                let states = solved.filters.get(index)?;
                if states.is_empty() || !solved.state_rule.active {
                    return None;
                }
                crate::laplace::StateSpaceFilter::output_truncation_limit(
                    solved.state_rule,
                    dt,
                    previous_dt,
                    reltol,
                    filter.output_abstol()?,
                    states.iter().copied(),
                )
            }
            LaplaceControlSlot::Coupled { index, abstol } => {
                let (rule, solved) = match solved {
                    None => (ctx.ddt_coefficients(index), self.solved_charge(index)?),
                    Some(solved) => {
                        let at = self
                            .dynamic_charge_slots
                            .iter()
                            .position(|&slot| slot == index)?;
                        let own = ctx.gear_derivatives.of(index);
                        let rule = own.filter(|_| solved.ddt_rule.active);
                        (*rule.unwrap_or(&solved.ddt_rule), *solved.charges.get(at)?)
                    }
                };
                if !rule.active || !*ctx.state_initialized.get(index)? || !solved.evaluated {
                    return None;
                }
                let output = crate::laplace::LaplaceOutputState {
                    weight: 1.0,
                    current: solved.charge,
                    previous: *ctx.state_values_prev.get(index)?,
                    older: *ctx.state_values_older.get(index)?,
                    slope: solved.rate,
                    previous_slope: *ctx.state_derivatives_prev.get(index)?,
                };
                crate::laplace::StateSpaceFilter::output_truncation_limit(
                    rule,
                    dt,
                    previous_dt,
                    reltol,
                    abstol,
                    std::iter::once(output),
                )
            }
        }
    }

    /// What the last evaluation gave the `ddt` operand of `slot`.
    fn solved_charge(&self, slot: usize) -> Option<SolvedCharge> {
        let ctx = &self.context;
        Some(SolvedCharge {
            charge: *ctx.state_values.get(slot)?,
            rate: *ctx.state_derivatives.get(slot)?,
            evaluated: *ctx.state_candidate_valid.get(slot)?
                == crate::vm::INTEGRATION_CANDIDATE_VALID,
        })
    }

    fn integral_outputs(&self) -> impl Iterator<Item = crate::laplace::LaplaceOutputState> + '_ {
        let ctx = &self.context;
        self.facts
            .runtime_layout(&self.model)
            .integral_slots
            .iter()
            .filter_map(|&slot| {
                if !ctx.state_initialized[slot]
                    || ctx.state_candidate_valid[slot] != crate::vm::INTEGRATION_CANDIDATE_VALID
                {
                    return None;
                }
                // The candidate gives the previous point translated by any
                // whole periods just crossed. Shift the older point with it.
                let previous = ctx.state_older_candidate[slot];
                let shift = previous - ctx.state_values_prev[slot];
                Some(crate::laplace::LaplaceOutputState {
                    weight: 1.,
                    current: ctx.state_values[slot],
                    previous,
                    older: ctx.state_values_older[slot] + shift,
                    slope: ctx.state_derivatives[slot],
                    previous_slope: ctx.state_derivatives_prev[slot],
                })
            })
    }

    /// Per-site absolute errors in ddt output or idt / idtmod input units.
    /// The samples belong to the last evaluated trial, never to an extra
    /// device evaluation. A kink or reset starts a fresh smooth interval.
    pub fn integration_estimates(
        &self,
        dt: f64,
    ) -> impl Iterator<Item = (usize, rspice_veriloga_runtime::IntegrationEstimate)> + '_ {
        self.integration_bounds(dt)
            .map(|bound| (bound.slot, bound.estimate))
    }

    fn integration_bounds(
        &self,
        dt: f64,
    ) -> impl Iterator<Item = rspice_veriloga_runtime::IntegrationBound> + '_ {
        let ctx = &self.context;
        let skip = self.integration_controls.is_empty() || self.discontinuity_rising();
        self.model
            .integration_tolerances
            .iter()
            .zip(&self.integration_controls)
            .filter_map(move |(site, control)| {
                if skip {
                    return None;
                }
                let slot = site.slot;
                let sample = control.sample(ctx, slot, site.operator)?;
                let rule = if site.operator == crate::canonical_ir::CanonicalStateOperator::Ddt {
                    ctx.ddt_coefficients(slot)
                } else {
                    ctx.state_integration_coefficients()
                };
                Some(rspice_veriloga_runtime::IntegrationBound {
                    slot,
                    estimate: control
                        .history
                        .estimate(sample, rule.into(), dt, control.abstol)?,
                    tolerance: control.abstol,
                    operator: site.operator.name(),
                })
            })
    }

    /// Tightest explicit control on the current or withdrawn trial.
    pub fn integration_truncation_limit(
        &self,
        solved: Option<&SolvedStep>,
        dt: f64,
    ) -> Option<rspice_veriloga_runtime::IntegrationBound> {
        if let Some(solved) = solved {
            return solved.integration_limit;
        }
        if self.integration_controls.is_empty() {
            return None;
        }
        self.integration_bounds(dt)
            .min_by(|a, b| a.estimate.limit.total_cmp(&b.estimate.limit))
    }

    /// A single per-instance walk combines explicit integration controls
    /// with the default state error budget independently of charge LTE.
    pub fn has_default_state_control(&self) -> bool {
        !self.integration_controls.is_empty()
            || !self
                .facts
                .runtime_layout(&self.model)
                .integral_slots
                .is_empty()
            || self
                .context
                .laplace_filters
                .iter()
                .any(|f| f.output_abstol().is_none())
    }

    pub fn default_state_truncation_limit(
        &self,
        solved: Option<&SolvedStep>,
        dt: f64,
        previous_dt: f64,
        reltol: f64,
        abstol: f64,
    ) -> Option<f64> {
        use crate::laplace::StateSpaceFilter;
        let local = self
            .integration_truncation_limit(solved, dt)
            .map(|bound| bound.estimate.limit);
        let rule = solved.map_or_else(
            || self.context.state_integration_coefficients(),
            |s| s.state_rule,
        );
        if !rule.active {
            return local;
        }
        let integral = |state| {
            // The input tolerance bounds an error in the integrand. Its
            // contribution to an integral over this step carries seconds.
            // Applying a voltage floor directly to e.g. volt-seconds would
            // hide the entire state of a nanosecond low-pass filter.
            StateSpaceFilter::output_truncation_limit(
                rule,
                dt,
                previous_dt,
                reltol,
                abstol * dt,
                std::iter::once(state),
            )
        };
        let mut limit = match solved {
            Some(s) => s
                .integrals
                .iter()
                .copied()
                .filter_map(integral)
                .reduce(f64::min),
            None => self
                .integral_outputs()
                .filter_map(integral)
                .reduce(f64::min),
        };
        if let Some(local) = local {
            limit = Some(limit.map_or(local, |value| value.min(local)));
        }
        for (i, filter) in self.context.laplace_filters.iter().enumerate() {
            if filter.output_abstol().is_some() {
                continue;
            }
            let bound = match solved {
                Some(s) => StateSpaceFilter::output_truncation_limit(
                    rule,
                    dt,
                    previous_dt,
                    reltol,
                    abstol,
                    s.filters.get(i)?.iter().copied(),
                ),
                None => filter.output_states().and_then(|states| {
                    StateSpaceFilter::output_truncation_limit(
                        rule,
                        dt,
                        previous_dt,
                        reltol,
                        abstol,
                        states,
                    )
                }),
            };
            if let Some(bound) = bound {
                limit = Some(limit.map_or(bound, |v| v.min(bound)));
            }
        }
        limit
    }

    /// Whether a step's error is estimated from anything in this instance.
    pub fn has_step_estimate(&self) -> bool {
        !self.dynamic_charge_slots.is_empty()
            || !self.context.laplace_filters.is_empty()
            || !self
                .facts
                .runtime_layout(&self.model)
                .integral_slots
                .is_empty()
    }

    /// Copy what the last evaluation gave the step's estimates, for a caller
    /// that withdraws that evaluation before it asks for them.
    pub fn keep_solved_step(&self, solved: &mut SolvedStep) {
        solved.integration_limit = self.integration_truncation_limit(None, self.context.timestep());
        solved.integrals.clear();
        solved.integrals.extend(self.integral_outputs());
        solved.charges.clear();
        solved.charges.extend(
            self.dynamic_charge_slots
                .iter()
                .map(|&slot| self.solved_charge(slot).unwrap_or_default()),
        );
        solved
            .filters
            .resize_with(self.context.laplace_filters.len(), Vec::new);
        for (states, filter) in solved.filters.iter_mut().zip(&self.context.laplace_filters) {
            states.clear();
            states.extend(filter.output_states().into_iter().flatten());
        }
        solved.ddt_rule = self.context.integration_coefficients();
        solved.state_rule = self.context.state_integration_coefficients();
    }

    /// Which of `operators` the analog body's bytecode uses.
    fn analog_operators_present<const N: usize>(
        &self,
        operators: [crate::canonical_ir::state::CanonicalStateOperator; N],
    ) -> [bool; N] {
        use crate::canonical_ir::CanonicalStateOperator as Operator;
        let mut seen = [false; Operator::ALL.len()];
        Self::for_each_bytecode_program(&self.model, false, &mut |program, _| {
            for (kind, _) in program
                .instructions
                .iter()
                .filter_map(Operator::bytecode_state)
            {
                seen[kind.index()] = true;
            }
        });
        operators.map(|operator| seen[operator.index()])
    }

    /// Apply a commit only after all runtime instances in the circuit have
    /// passed [`Self::validate_advance_state`].
    pub fn apply_validated_advance_state(&mut self) {
        let discontinuity = self.discontinuity_pending();
        self.capture_dynamic_charge_rotation();
        if !self.integration_controls.is_empty() {
            self.accept_integration_controls();
        }
        self.context.apply_validated_advance_state();
        self.publish_dynamic_charge_history(discontinuity);
        self.prev_discontinuity = discontinuity;
    }

    /// Retire an accepted sample only during the infallible rotation, never
    /// on a Newton retry. Save the integrand itself so wrapping cannot turn
    /// a one-period phase change into a spurious large rate error.
    fn accept_integration_controls(&mut self) {
        let ctx = &self.context;
        let dt = ctx.timestep();
        let restart = self.discontinuity_rising() || dt <= 0.0;
        for (site, control) in self
            .model
            .integration_tolerances
            .iter()
            .zip(&mut self.integration_controls)
        {
            let sample = if restart {
                None
            } else {
                control.sample(ctx, site.slot, site.operator)
            };
            control.history.accept_sample(sample, dt);
        }
    }

    /// Record what each charge slot's older lane, candidate status and
    /// accepted-history flag hold immediately before the rotation runs.
    fn capture_dynamic_charge_rotation(&mut self) {
        for (scratch, &slot) in self
            .dynamic_charge_rotation_scratch
            .iter_mut()
            .zip(self.dynamic_charge_slots.iter())
        {
            *scratch = DynamicChargeRotation {
                alternations: scratch.alternations,
                rings: false,
                ignored: scratch.ignored,
                older: self
                    .context
                    .state_values_older
                    .get(slot)
                    .copied()
                    .unwrap_or(0.0),
                status: self
                    .context
                    .state_candidate_valid
                    .get(slot)
                    .copied()
                    .unwrap_or(0),
                initialized: self
                    .context
                    .state_initialized
                    .get(slot)
                    .copied()
                    .unwrap_or(false),
            };
        }
    }

    /// Promote the captured older charge into the third-back lane, for the
    /// slots the rotation actually advanced.
    ///
    /// Which those are is read off the candidate status rather than guessed
    /// from the values: the rotation retires a published candidate and leaves
    /// every other slot — never evaluated, idle since its last acceptance, or
    /// owned by a limiter — exactly as it found it, so a slot advanced its
    /// history if and only if its status changed. Comparing the charges
    /// instead would miss a settled signal, whose successive accepted values
    /// are equal while its history is still moving.
    ///
    /// A site's first accepted point has no third charge behind it, and
    /// leaving a zero there is not a neutral placeholder: it is a full-scale
    /// step away from the operating-point charge the other three lanes hold,
    /// and the third-order divided difference built from it collapses the
    /// timestep to nothing. The native families never meet this because they
    /// seed all four of their charge lanes at the operating point, so their
    /// differences start at zero. Seeding from the rotation's own result gives
    /// a site the same start.
    fn publish_dynamic_charge_history(&mut self, discontinuity: bool) {
        if self.dynamic_charge_slots.is_empty() {
            return;
        }
        let [hp, hpp] = self.ddt_intervals;
        let h = if discontinuity {
            0.0
        } else {
            ddt_history::interval(self.context.integration_coefficients())
        };
        self.ddt_intervals = [h, hp];
        let trapezoid = ddt_history::Trapezoid::new(h, hp, hpp);
        for ((third_back, captured), &slot) in self
            .dynamic_charge_third_back
            .iter_mut()
            .zip(&mut self.dynamic_charge_rotation_scratch)
            .zip(self.dynamic_charge_slots.iter())
        {
            let DynamicChargeRotation {
                older,
                status,
                initialized,
                ..
            } = *captured;
            let status_after = self
                .context
                .state_candidate_valid
                .get(slot)
                .copied()
                .unwrap_or(status);
            if status_after == status {
                captured.alternations = 0;
                continue;
            }
            // A smooth cubic under step growth can give three alternating
            // departures from a quadratic. Require two complete cycles if
            // the changing curvature could account for those departures.
            if initialized
                && !self.context.gear_derivatives.contains(slot)
                && let Some(rule) = &trapezoid
                && let Some(quadratic) = rule.alternates(
                    [
                        self.context.state_values_prev[slot],
                        self.context.state_values_older[slot],
                        older,
                        *third_back,
                    ],
                    self.context.state_derivatives_prev[slot],
                )
            {
                captured.alternations = captured.alternations.saturating_add(1);
                captured.rings = !captured.ignored
                    && (captured.alternations >= 4 || (captured.alternations == 3 && quadratic));
            } else {
                captured.alternations = 0;
            }
            *third_back = if initialized {
                older
            } else {
                self.context
                    .state_values_older
                    .get(slot)
                    .copied()
                    .unwrap_or(older)
            };
        }
    }

    /// Visit the dynamic charge of every `ddt` operand this instance owns,
    /// as the latest evaluation left it, paired with its accepted history.
    ///
    /// Nothing is collected and nothing is evaluated: the walk that consumes
    /// these reduces them to one bound, so handing it a borrowed record per
    /// operand keeps a deck of thousands of instances from allocating a
    /// history vector per instance per accepted step.
    ///
    /// The candidate charge is the one the last Newton load wrote into the
    /// site's own lane, which is exactly the charge ngspice's `CKTterr`
    /// differences: it estimates the error of the step that was solved from
    /// the state the final `DEVload` left, and never re-evaluates a device to
    /// ask again at the solved point. Re-evaluating here would cost a full
    /// model evaluation per instance per candidate step — the dominant cost in
    /// a Verilog-A transient — to answer a question already answered.
    ///
    /// A site whose `ddt` did not execute this step holds the charge its last
    /// acceptance restored, which equals its own previous accepted value and
    /// so differences to nothing. That is the right answer for a site that is
    /// not integrating rather than a stale one.
    ///
    /// `solved` is what the host of a mixed module kept of that load before it
    /// put the trial back; without it the instance's own lane is read.
    pub fn visit_dynamic_charges(
        &self,
        solved: Option<&SolvedStep>,
        visit: &mut dyn FnMut(RuntimeDynamicCharge),
    ) {
        let charge = |index: usize, slot: usize| {
            let solved = match solved {
                Some(solved) => solved.charges.get(index).copied(),
                None => self.solved_charge(slot),
            };
            let (Some(solved), Some(&previous), Some(&older), Some(&companion_previous)) = (
                solved,
                self.context.state_values_prev.get(slot),
                self.context.state_values_older.get(slot),
                self.context.state_derivatives_prev.get(slot),
            ) else {
                return None;
            };
            if !self
                .context
                .state_initialized
                .get(slot)
                .copied()
                .unwrap_or(false)
            {
                return None;
            }
            Some(RuntimeDynamicCharge {
                current: solved.charge,
                previous,
                older,
                third_back: self.dynamic_charge_third_back[index],
                companion_previous,
                index,
                companion: solved.rate,
                on_gear: self.context.gear_derivatives.contains(slot),
            })
        };
        let plan = self.model.row_charges.as_ref();
        let lanes = plan.map_or(0, crate::row_charge::RowChargePlan::lane_count);
        let sites = self.dynamic_charge_slots.len() - lanes;
        for (index, &slot) in self.dynamic_charge_slots[..sites].iter().enumerate() {
            if let Some(charge) = charge(index, slot) {
                visit(charge);
            }
        }
        // A row's error is its summed charge's, as ngspice estimates an OSDI
        // device's: the estimate is read off the row's charge, which is the
        // signed sum of the charges its contributions integrate.
        let Some(plan) = plan else {
            return;
        };
        for (row, lanes) in plan.rows().enumerate() {
            let summed = lanes.iter().try_fold(
                RuntimeDynamicCharge {
                    current: 0.0,
                    previous: 0.0,
                    older: 0.0,
                    third_back: 0.0,
                    companion_previous: 0.0,
                    index: sites + row,
                    companion: 0.0,
                    on_gear: false,
                },
                |sum, &(lane, sign)| {
                    let lane = charge(sites + lane, plan.lane_slot(lane))?;
                    Some(RuntimeDynamicCharge {
                        current: sum.current + sign * lane.current,
                        previous: sum.previous + sign * lane.previous,
                        older: sum.older + sign * lane.older,
                        third_back: sum.third_back + sign * lane.third_back,
                        companion_previous: sum.companion_previous + sign * lane.companion_previous,
                        index: sum.index,
                        companion: sum.companion + sign * lane.companion,
                        on_gear: sum.on_gear || lane.on_gear,
                    })
                },
            );
            if let Some(summed) = summed {
                visit(summed);
            }
        }
    }

    /// How many charges [`Self::visit_dynamic_charges`] has to visit: one for
    /// each `ddt` with a history of its own and one for each row whose
    /// contributions integrate theirs.
    pub fn dynamic_charge_count(&self) -> usize {
        let slots = self.dynamic_charge_slots.len();
        self.model
            .row_charges
            .as_ref()
            .map_or(slots, |plan| slots - plan.lane_count() + plan.rows().len())
    }

    /// The `ddt` records that integrate the charge `index` of
    /// [`Self::visit_dynamic_charges`].
    pub fn charge_ddt_slots(&self, index: usize) -> Vec<usize> {
        let Some(plan) = self.model.row_charges.as_ref() else {
            return vec![self.dynamic_charge_slots[index]];
        };
        let sites = self.dynamic_charge_slots.len() - plan.lane_count();
        match index.checked_sub(sites) {
            None => vec![self.dynamic_charge_slots[index]],
            Some(row) => plan
                .rows()
                .nth(row)
                .into_iter()
                .flatten()
                .map(|&(lane, _)| plan.lane_slot(lane))
                .collect(),
        }
    }

    /// How far the charge `index` of [`Self::visit_dynamic_charges`] may be
    /// off by rounding alone, in the last evaluation: by half an ulp of each
    /// unknown it is computed from, as its derivatives pass that on, and half
    /// an ulp of its own.
    pub fn charge_rounding(&self, index: usize) -> f64 {
        self.charge_ddt_slots(index)
            .into_iter()
            .map(|slot| {
                let unknowns = self.context.charge_ledger.size_along_unknowns(slot);
                0.5 * f64::EPSILON * (unknowns + self.context.state_values[slot].abs())
            })
            .sum()
    }

    /// The `ddt` records of this module that nest ([`crate::codegen::CompiledModel::nested_derivatives`]).
    pub fn nested_derivatives(&self) -> &[crate::codegen::NestedDerivative] {
        self.model.nested_derivatives()
    }

    /// The operand of each `ddt`: the slot of its record, the circuit nodes
    /// whose potentials it holds, 0 for ground, and the slots of the `ddt`s
    /// whose values it holds, as far as arithmetic takes them.
    pub fn ddt_operands(&self) -> impl Iterator<Item = (usize, Vec<usize>, &[u32])> {
        (self.model.rate_flow.operands.iter())
            .map(|(slot, from)| (*slot as usize, self.nodes_of(from), from.rates.as_slice()))
    }

    /// The branches whose voltage this instance sets: the circuit nodes at
    /// their ends, 0 for ground, and what the voltage is formed from, as in
    /// [`Self::ddt_operands`].
    pub fn voltage_branches(&self) -> impl Iterator<Item = ([usize; 2], Vec<usize>, Vec<u32>)> {
        let model = &self.model;
        (model.branch_sources.iter().enumerate())
            .filter(|&(ordinal, source)| !source.indirect && self.branch_active[ordinal])
            .map(move |(ordinal, source)| {
                let ends = [&source.pos, &source.neg].map(|end| self.circuit_node(end));
                let (mut nodes, mut rates) = (Vec::new(), Vec::new());
                for (program, from) in &model.rate_flow.voltages {
                    if self.program_active[*program]
                        && model.stamp_programs[*program].branch_ordinal == Some(ordinal)
                    {
                        nodes.extend(self.nodes_of(from));
                        rates.extend(&from.rates);
                    }
                }
                (ends, nodes, rates)
            })
    }

    /// Prove the module is a prescribed source with no dynamic operators,
    /// analog feedback, task effects or noise. A nonlinear load can require
    /// an additionally time-independent source.
    #[doc(hidden)]
    pub fn is_instantaneous_drive(&self, allow_time: bool) -> bool {
        use crate::codegen::BytecodeProgram;
        use Instruction::*;
        let discrete = |code: &BytecodeProgram| {
            code.instructions.iter().all(|op| {
                // Pure real and integer operations depend only on the admitted
                // inputs. Locals cache intermediate values within this program.
                pure_parameter_arity(op).is_some()
                    || (allow_time && matches!(op, PushTime))
                    || matches!(
                        op,
                        PushVariable(_)
                            | DiscreteValue
                            | IntegerArithmetic(_)
                            | Shl
                            | Shr
                            | BitAnd
                            | BitOr
                            | BitXor
                            | StoreLocal(_)
                            | LoadLocal(_)
                            | JumpIfFalse(_)
                            | Jump(_)
                    )
            })
        };
        let model = &self.model;
        if model.internal_nodes != 0
            || !model.shorting_switches.is_empty()
            || !model.analog_operator_origins.is_empty()
            || !model.noise_sources.is_empty()
            || model.assignment_steps.iter().any(|step| {
                !matches!(step, AssignmentStep::Assign(assignment) if discrete(&assignment.program))
            })
        {
            return false;
        }
        for (index, program) in model.stamp_programs.iter().enumerate() {
            if !self.program_active[index] {
                continue;
            }
            if program.indirect
                || !program.jacobian_programs.is_empty()
                || !program.reactive_jacobians.is_empty()
                || !discrete(&program.value_program)
            {
                return false;
            }
        }
        true
    }

    fn nodes_of(&self, from: &crate::codegen::FormedFrom) -> Vec<usize> {
        from.nodes
            .iter()
            .map(|node| self.circuit_node(node))
            .collect()
    }

    /// The circuit node of `index`, 0 for ground.
    fn circuit_node(&self, index: &StampIndex) -> usize {
        self.stamp_index_to_node(index).map_or(0, |row| row + 1)
    }

    /// Have the `ddt`s `slots` take Gear's rule from the next evaluation on,
    /// while the circuit takes the trapezoid. Returns whether one of them did
    /// not yet.
    ///
    /// Gear's rule takes no rate of the step before, so an error in such a
    /// rate ends there. It is for a `ddt` whose charge holds another rate,
    /// and for that rate's own `ddt`.
    pub fn put_ddt_on_gear(&mut self, slots: &[usize]) -> bool {
        let mut new = false;
        for &slot in slots {
            new |= self.context.gear_derivatives.insert(slot);
        }
        new
    }

    /// Whether [`Self::put_ddt_on_gear`] holds for any `ddt`.
    pub fn has_ddt_on_gear(&self) -> bool {
        !self.context.gear_derivatives.is_empty()
    }

    /// Have every `ddt` take the circuit's rule again.
    pub fn release_ddt_from_gear(&mut self) {
        self.context.gear_derivatives.clear();
    }

    /// Gear's rule for the step to come, or `None` where the circuit's own
    /// step is not the trapezoid's at order two.
    pub fn set_gear_rule(&mut self, rule: Option<crate::vm::IntegrationCoefficients>) {
        self.context.gear_derivatives.set_rule(rule);
    }

    /// Whether this model defines behavior for the initial nodeset solve.
    pub fn requires_nodeset_phase(&self) -> bool {
        self.model.requires_nodeset_phase
    }

    /// Where the operator owning slot `slot` of state family `family` (a
    /// canonical operator name: `idt`, `laplace`, `absdelay`, ...) was
    /// written.
    pub fn analog_operator_origin(
        &self,
        family: &str,
        slot: usize,
    ) -> Option<&crate::codegen::AnalogOperatorOrigin> {
        self.model.analog_operator_origin(family, slot)
    }

    /// Every analog operator with state the compile recorded, by family and
    /// slot.
    pub fn analog_operator_origins(&self) -> &[crate::codegen::AnalogOperatorOrigin] {
        self.model.analog_operator_origins()
    }

    /// The compiled module's identity, available before analysis initialization.
    pub fn model_name(&self) -> &str {
        &self.model.name
    }

    /// The equation selected at compile time, including for a sealed model.
    pub fn limexp_mode(&self) -> crate::LimexpMode {
        self.model.limexp
    }

    /// Whether this variable slot stores the integral at the most recent
    /// reset of an `idt` operator. Includes operators in child modules.
    pub fn is_integral_origin(&self, slot: usize) -> bool {
        self.model
            .variable_names
            .get(slot)
            .is_some_and(|name| crate::semantic::is_integral_origin(name))
    }

    /// The variables some path of the analog block reads before assigning
    /// them, in storage order, an array once by its own name. Each keeps its
    /// value from the last accepted point (VAMS-2023 sections 4.5.10 and
    /// 5.10.2), which is state outside the circuit unknowns.
    pub fn retained_variables(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for name in self
            .model
            .evaluation_input_variables
            .iter()
            .filter_map(|&slot| self.model.variable_names.get(slot))
        {
            let name = name.split_once('[').map_or(name.as_str(), |(base, _)| base);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Source identity used to match an instance across circuit reconstruction.
    pub fn source_digest(&self) -> &str {
        &self.model.source_digest
    }

    /// Give the instance its open-file table: the host's, over the run's
    /// files, which `$fopen`, `$fscanf` and the file output tasks use.
    pub fn set_analog_files(&mut self, files: Box<dyn rspice_veriloga_runtime::AnalogFileTable>) {
        self.context.analog_files = Some(files);
    }

    /// The model's value-returning system-function calls, by site, for a
    /// host that answers their plusarg queries.
    pub fn analog_system_sites(&self) -> &[rspice_veriloga_runtime::AnalogSystemSite] {
        self.context
            .analog_system
            .as_deref()
            .map_or(&[], |system| system.sites())
    }

    /// Every quantity a `$simprobe` of the model can ask for, with the call
    /// that asks. A probe's place in this list is its number.
    pub fn analog_probes(
        &self,
    ) -> impl Iterator<
        Item = (
            &rspice_veriloga_runtime::AnalogSystemSite,
            &rspice_veriloga_runtime::AnalogProbe,
        ),
    > {
        self.context
            .analog_system
            .as_deref()
            .into_iter()
            .flat_map(|system| system.probes())
    }

    /// Set what probe `number` reads until it is set again. One never set
    /// names nothing, and its call gives its default.
    pub fn set_analog_probe(&mut self, number: usize, value: f64) {
        if let Some(system) = &mut self.context.analog_system {
            system.set_probed(number, value);
        }
    }

    /// What probe `number` reads, once it is set.
    pub fn analog_probe(&self, number: usize) -> Option<f64> {
        self.context.analog_system.as_deref()?.probed(number)
    }

    /// Whether the host gave the instance a file table.
    pub fn has_analog_files(&self) -> bool {
        self.context.analog_files.is_some()
    }

    /// The warnings the instance's file table raised at accepted points
    /// (a `$fopen` the run refused, a `$fscanf` of a bad descriptor), to
    /// report once.
    pub fn take_analog_file_warnings(&mut self) -> Vec<String> {
        self.context
            .analog_files
            .as_mut()
            .map(|files| files.take_warnings())
            .unwrap_or_default()
    }

    /// The run's random seed. A `$random` or `$arandom` without a seed draws
    /// from the instance's stream, which starts from the seed and the
    /// instance's name ([`rspice_veriloga_runtime::instance_stream_seed`]);
    /// a `"global"` one draws from the design's, which starts from the seed
    /// itself, as the digital kernel's `$random` does.
    pub fn set_analog_random_seed(&mut self, seed: i32) {
        if let Some(system) = &mut self.context.analog_system {
            system.set_stream_seeds(seed);
        }
    }

    /// The host's plusarg answers, one per [`Self::analog_system_sites`]
    /// entry: `Some` where a plusarg matched, with `$value$plusargs`'s
    /// converted value.
    pub fn set_analog_plusargs(&mut self, resolved: Vec<Option<f64>>) -> Result<(), VmError> {
        match &mut self.context.analog_system {
            Some(system) => system
                .set_plusargs(resolved)
                .map_err(VmError::InvalidRuntimeConfiguration),
            None if resolved.is_empty() => Ok(()),
            None => Err(VmError::InvalidRuntimeConfiguration(
                "plusarg answers for a model without system-function sites".into(),
            )),
        }
    }

    /// Consume the analog task calls published by accepted-state application.
    /// The analysis host owns output delivery and simulation control; a JIT
    /// helper never prints, suspends the engine, or exits the host process.
    pub fn drain_accepted_analog_tasks(
        &mut self,
    ) -> impl Iterator<Item = rspice_veriloga_runtime::AnalogTaskInvocation> + '_ {
        self.context.drain_accepted_analog_tasks()
    }

    /// Snapshot the first requested candidate task without accepting or
    /// consuming it. Empty journals allocate nothing.
    pub fn first_candidate_analog_task(
        &self,
        kind: rspice_veriloga_runtime::AnalogTaskKind,
    ) -> Result<Option<rspice_veriloga_runtime::AnalogTaskEvent<'_>>, VmError> {
        Ok(self
            .context
            .candidate_analog_tasks()?
            .iter()
            .find(|call| call.kind == kind)
            .map(|call| rspice_veriloga_runtime::AnalogTaskEvent {
                instance: &self.name,
                path: Self::task_path(&self.model, call.site),
                model: &self.model.name,
                source: Self::task_source(&self.model, call.site),
                call: self.typed_task_call(call.clone()),
                files: None,
            }))
    }

    /// After a rollback replaced this instance with an image taken before
    /// `rejected`'s attempt, keep the `$debug` and `$fdebug` calls that
    /// attempt's evaluations made: they print even for a rejected point (LRM
    /// 2.4 sections 9.4.6 and 9.5.9), and the next accepted point publishes
    /// them.
    pub fn keep_debug_analog_tasks_of(&mut self, rejected: &mut Self) {
        self.context
            .keep_debug_analog_tasks_of(&mut rejected.context);
    }

    /// Whether accepted calls remain to be delivered by the analysis host.
    pub fn has_accepted_analog_tasks(&self) -> bool {
        self.context.has_accepted_analog_tasks()
    }

    /// Whether a numerical point can request host effects. Initialization-only
    /// tasks do not require ordered frequency-point evaluation.
    pub fn has_point_analog_tasks(&self) -> bool {
        *self.facts.point_tasks.get_or_init(|| {
            use crate::codegen::AssignmentStep;
            let mut pending = vec![self.model.assignment_steps.as_slice()];
            while let Some(steps) = pending.pop() {
                for step in steps {
                    match step {
                        AssignmentStep::Task(_) => return true,
                        AssignmentStep::Loop { body, .. } => pending.push(body),
                        AssignmentStep::Initialization { .. }
                        | AssignmentStep::Assign(_)
                        | AssignmentStep::AssignIndexed { .. } => {}
                    }
                }
            }
            false
        })
    }

    /// Deliver accepted calls with their instance identity, without cloning
    /// names or running a numerical/observation pass.
    pub fn visit_accepted_analog_tasks(
        &mut self,
        consume: &mut dyn FnMut(rspice_veriloga_runtime::AnalogTaskEvent<'_>),
    ) {
        if !self.context.has_accepted_analog_tasks() {
            return;
        }
        // A file task's delivery writes through the instance's own table, so
        // the calls leave the journal before the table is lent out.
        let calls: Vec<_> = self.context.drain_accepted_analog_tasks().collect();
        for call in calls {
            let call = self.typed_task_call(call);
            let files = if call.kind.writes_file() {
                self.context.analog_files_mut()
            } else {
                None
            };
            consume(rspice_veriloga_runtime::AnalogTaskEvent {
                instance: &self.name,
                path: Self::task_path(&self.model, call.site),
                model: &self.model.name,
                source: Self::task_source(&self.model, call.site),
                call,
                files,
            });
        }
    }

    /// The path below the instance of the module that makes the call at `site`.
    fn task_path(model: &CompiledModel, site: u32) -> &str {
        model.analog_task(site).map_or("", |task| &task.instance)
    }

    fn task_source(
        model: &CompiledModel,
        site: u32,
    ) -> Option<rspice_veriloga_runtime::AnalogTaskSource<'_>> {
        model
            .analog_task_origin(site)
            .map(|origin| rspice_veriloga_runtime::AnalogTaskSource {
                file: &origin.file,
                line: origin.line,
            })
    }

    /// An output call journals only its numeric operands; the model's task
    /// table restores the string literals and the integer typing, in source
    /// order, so the host formats what the author wrote.
    fn typed_task_call(
        &self,
        mut call: rspice_veriloga_runtime::AnalogTaskInvocation,
    ) -> rspice_veriloga_runtime::AnalogTaskInvocation {
        use crate::analog_tasks::AnalogTaskOperand;
        use rspice_veriloga_runtime::AnalogTaskArgument;
        if !call.kind.records_operands() {
            return call;
        }
        let Some(task) = self.model.analog_task(call.site) else {
            return call;
        };
        let mut values = call.arguments.iter();
        let mut arguments = Vec::with_capacity(task.arguments.len());
        for operand in &task.arguments {
            let value = match operand {
                AnalogTaskOperand::String(text) => {
                    arguments.push(AnalogTaskArgument::String(text.to_string()));
                    continue;
                }
                AnalogTaskOperand::Real(_)
                | AnalogTaskOperand::Integer(_)
                | AnalogTaskOperand::StringIndex { .. } => values.next(),
            };
            let Some(AnalogTaskArgument::Real(value)) = value else {
                return call;
            };
            arguments.push(match operand {
                AnalogTaskOperand::Integer(_) => AnalogTaskArgument::Integer(value.round() as i64),
                AnalogTaskOperand::StringIndex { values, .. } => {
                    let text = if *value == -1.0 {
                        format!("{}{}", self.name, task.instance)
                    } else if *value < 0.0 {
                        self.context.run_time_string(*value).unwrap_or_default()
                    } else {
                        values
                            .get(*value as usize)
                            .map(ToString::to_string)
                            .unwrap_or_default()
                    };
                    AnalogTaskArgument::String(text)
                }
                _ => AnalogTaskArgument::Real(*value),
            });
        }
        call.arguments = arguments.into_boxed_slice();
        call
    }

    /// Capture the accepted state, and nothing derived from it.
    ///
    /// The payload carries the variable array as the last evaluation left it,
    /// which under a CFG plan is the slots that plan reads and not every
    /// declared name. Filling the rest would mean running the observation pass
    /// here, and this method takes `&self` so that it cannot: a ten-second
    /// compile at the first checkpoint of a hisimhv-class deck is not
    /// acceptable, and a value computed after the fact for a reader is not
    /// accepted state. A resume does not need them either — the roots the pass
    /// writes are the only slots anything reads before writing, which is what
    /// `runtime_veriloga_checkpoint_resumes_a_partly_live_variable_array_exactly`
    /// in `rspice-core`'s `transient_checkpoint` suite pins.
    pub fn checkpoint_state(&self) -> Result<VerilogADeviceCheckpoint, VmError> {
        self.validate_initialization_ready()?;
        let checkpoint = VerilogADeviceCheckpoint {
            instance_name: self.name.clone(),
            model_name: self.model.name.clone(),
            source_digest: self.model.source_digest.clone(),
            shape_identity: self.checkpoint_shape_identity(),
            state_version: RUNTIME_CHECKPOINT_STATE_VERSION,
            integration_history: self
                .integration_controls
                .iter()
                .map(|control| control.history)
                .collect(),
            ddt_history: DdtHistory::capture(
                self.ddt_intervals,
                &self.dynamic_charge_third_back,
                &self.dynamic_charge_rotation_scratch,
                self.dynamic_charge_slots
                    .iter()
                    .map(|&slot| self.context.gear_derivatives.contains(slot)),
            ),
            accepted: self.context.accepted_checkpoint()?,
            prev_discontinuity: self.prev_discontinuity,
        };
        self.validate_checkpoint_state(&checkpoint)?;
        Ok(checkpoint)
    }

    pub fn validate_checkpoint_state(
        &self,
        checkpoint: &VerilogADeviceCheckpoint,
    ) -> Result<(), VmError> {
        let invalid = |message: String| VmError::InvalidNumericResult(message);
        if checkpoint.state_version != RUNTIME_CHECKPOINT_STATE_VERSION {
            return Err(invalid(format!(
                "unsupported runtime checkpoint state version {}",
                checkpoint.state_version
            )));
        }
        if checkpoint.instance_name != self.name
            || checkpoint.model_name != self.model.name
            || checkpoint.source_digest != self.model.source_digest
            || checkpoint.shape_identity != self.checkpoint_shape_identity()
        {
            return Err(invalid(
                "runtime checkpoint device identity or resolved shape does not match".into(),
            ));
        }
        if checkpoint.integration_history.len() != self.integration_controls.len()
            || checkpoint
                .integration_history
                .iter()
                .any(|history| !history.valid())
        {
            return Err(invalid(
                "invalid checkpoint integration histories or site count".into(),
            ));
        }
        if checkpoint.ddt_history.sites.len() != self.dynamic_charge_slots.len()
            || !checkpoint.ddt_history.valid()
        {
            return Err(invalid(
                "invalid checkpoint ddt history or site count".into(),
            ));
        }
        let bound_step_index = self.facts.bound_step_slot;
        for (index, value) in checkpoint.accepted.variables.iter().copied().enumerate() {
            if self
                .model
                .switch_branch_variables
                .binary_search(&index)
                .is_ok()
                && !matches!(value, 0.0 | 1.0)
            {
                return Err(invalid(
                    "checkpoint switch-branch source kind is invalid".into(),
                ));
            }
            if Some(index) == self.facts.discontinuity_slot
                && !matches!(value, 0.0 | 1.0 | 2.0 | 3.0)
            {
                return Err(invalid(
                    "checkpoint $discontinuity flags are invalid".into(),
                ));
            }
            let allowed_bound_infinity = Some(index) == bound_step_index && value == f64::INFINITY;
            if !value.is_finite() && !allowed_bound_infinity {
                return Err(invalid(format!(
                    "checkpoint variable {index} is non-finite outside the $bound_step sentinel"
                )));
            }
        }
        self.context
            .validate_accepted_checkpoint(&checkpoint.accepted)
    }

    /// Infallible injection after collection-wide validation.
    pub fn apply_validated_checkpoint_state(&mut self, checkpoint: &VerilogADeviceCheckpoint) {
        self.context
            .restore_accepted_checkpoint(&checkpoint.accepted);
        self.configure_sampled_delays();
        self.ddt_intervals = checkpoint.ddt_history.intervals;
        for (control, &history) in self
            .integration_controls
            .iter_mut()
            .zip(&checkpoint.integration_history)
        {
            control.history = history;
        }
        self.context.gear_derivatives.clear();
        for (((third, rotation), &slot), site) in self
            .dynamic_charge_third_back
            .iter_mut()
            .zip(&mut self.dynamic_charge_rotation_scratch)
            .zip(self.dynamic_charge_slots.iter())
            .zip(&checkpoint.ddt_history.sites)
        {
            *third = site.third_back;
            rotation.alternations = site.alternations;
            if site.gear {
                self.context.gear_derivatives.insert(slot);
            }
        }
        self.prev_discontinuity = checkpoint.prev_discontinuity;
    }

    /// Reopen the checkpoint's open files in the host's table, after
    /// [`Self::apply_validated_checkpoint_state`]: a file the instance wrote
    /// is cut back to what it held at the checkpoint, and one it read must
    /// still hold what it read. Fails when the files changed underneath.
    pub fn restore_checkpoint_files(
        &mut self,
        checkpoint: &VerilogADeviceCheckpoint,
    ) -> Result<(), VmError> {
        self.context.restore_checkpoint_files(&checkpoint.accepted)
    }

    /// Continue one analysis in a rebuilt instance whose configuration is
    /// already resolved. Keep its physical analysis identity: the transient
    /// checkpoint default must not make the next DC preparation reinitialize it.
    fn apply_validated_analysis_continuation_state(
        &mut self,
        checkpoint: &VerilogADeviceCheckpoint,
    ) {
        let analysis = self.context.analysis_type;
        let analysis_phase = self.context.analysis_phase;
        let evaluation_mode = self.context.evaluation_mode;
        self.apply_validated_checkpoint_state(checkpoint);
        self.context.analysis_type = analysis;
        self.context.analysis_phase = analysis_phase;
        self.context.evaluation_mode = evaluation_mode;
    }

    /// Prepare a rebuilt instance without executing its initializers or changing
    /// the live target. The outer host verifies semantic terminal mapping; this
    /// device validates provenance and shape and refreshes static activation
    /// using the accepted state and the target's resolved configuration.
    pub fn prepare_analysis_continuation(
        &self,
        source: &VerilogADeviceCheckpoint,
    ) -> Result<Self, VmError> {
        if !source.instance_name.eq_ignore_ascii_case(&self.name)
            || source.model_name != self.model.name
            || source.source_digest != self.model.source_digest
        {
            return Err(VmError::InvalidNumericResult(
                "analysis continuation device identity does not match".into(),
            ));
        }
        let mut checkpoint = source.clone();
        checkpoint.instance_name = self.name.clone();
        checkpoint.shape_identity = self.checkpoint_shape_identity();
        self.validate_checkpoint_state(&checkpoint)?;
        let mut target = self.clone();
        target.apply_validated_analysis_continuation_state(&checkpoint);
        target.try_refresh_static_conditions()?;
        Ok(target)
    }

    fn checkpoint_shape_identity(&self) -> SmolStr {
        let mut hasher = blake3::Hasher::new();
        // The source digest alone cannot distinguish elaborations of a
        // parameterized hierarchy. Keep this off the Newton and retry paths.
        hasher.update(b"rspice-instance-checkpoint-v2\0");
        hasher.update(&crate::canonical_ir::CANONICAL_IR_SCHEMA_VERSION.to_le_bytes());
        hasher.update(compiled_model_layout_identity(&self.model).0.as_bytes());
        let mut add_bytes = |bytes: &[u8]| {
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        };
        add_bytes(self.model.name.as_bytes());
        add_bytes(self.model.source_digest.as_bytes());
        add_bytes(self.name.as_bytes());
        add_bytes(&self.context.port_connected);
        add_bytes(&self.context.param_given);
        hasher.update(&self.context.multiplicity.to_bits().to_le_bytes());
        for value in [
            self.context.parameters.len(),
            self.node_mapping.len(),
            self.internal_node_indices.len(),
            self.branch_current_indices.len(),
            self.branch_equation_abstols.len(),
            self.context.variables.len(),
            self.context.state_values.len(),
            self.context.delay_buffers.len(),
            self.context.transition_filters.len(),
            self.context.slew_filters.len(),
            self.context.cross_detectors.len(),
            self.context.laplace_filters.len(),
            self.context.zi_filters.len(),
        ] {
            hasher.update(&(value as u64).to_le_bytes());
        }
        for value in self
            .context
            .parameters
            .iter()
            .chain(self.branch_equation_abstols.iter())
            .chain(
                self.integration_controls
                    .iter()
                    .map(|control| &control.abstol),
            )
        {
            hasher.update(&value.to_bits().to_le_bytes());
        }
        for value in self
            .node_mapping
            .iter()
            .chain(self.internal_node_indices.iter())
            .chain(self.branch_current_indices.iter())
        {
            hasher.update(&(*value as u64).to_le_bytes());
        }
        SmolStr::new(hasher.finalize().to_hex().as_str())
    }

    /// Whether `$discontinuity` newly fired since the last accepted step, or
    /// the candidate steps the solution as an analog event does: at the point
    /// its events fired, which restarts the integration there, and over the
    /// interval leaving it, whose values act from that instant and so step
    /// away from the left limit the point solved — history from before the
    /// instant predicts a solution this interval never had.
    pub fn discontinuity_rising(&self) -> bool {
        (self.discontinuity_pending() && !self.prev_discontinuity)
            || self.context.event_lane_stepped
            || self.context.accepted_event_step.is_some()
            || self.context.delay_step_arrives()
            || self.model.switch_branch_variables.iter().any(|&index| {
                self.discrete_state_value(index).is_some_and(|accepted| {
                    self.context
                        .variables
                        .get(index)
                        .is_some_and(|candidate| *candidate != accepted)
                })
            })
    }

    /// Set the circuit node indices for internal nodes
    ///
    /// Called during circuit setup when the solver allocates nodes for internal nodes.
    pub fn set_internal_node_indices(&mut self, indices: &[usize]) {
        self.try_set_internal_node_indices(indices)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' internal-node mapping failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// Checked internal-node mapping update.
    pub fn try_set_internal_node_indices(&mut self, indices: &[usize]) -> Result<(), VmError> {
        Self::validate_solver_indices("internal-node", indices, self.internal_node_indices.len())?;
        std::sync::Arc::make_mut(&mut self.internal_node_indices).copy_from_slice(indices);
        self.rebuild_matrix_indices();
        Ok(())
    }

    /// Place the trailing terminals the card left out, one circuit node each,
    /// in terminal order. `$port_connected` still reads them unconnected.
    ///
    /// Until this is called they sit on node 0. The Verilog-AMS LRM makes an
    /// unconnected port's net an implicit net local to the instance instead,
    /// as OSDI simulators build it: a module that ties such a port itself,
    /// `Temp(t) <+ 0`, then ties its own net rather than stamping a branch
    /// from ground to ground.
    pub fn try_set_unconnected_terminal_indices(
        &mut self,
        indices: &[usize],
    ) -> Result<(), VmError> {
        let connected = self
            .context
            .port_connected
            .iter()
            .take_while(|connected| **connected != 0)
            .count()
            .min(self.node_mapping.len());
        Self::validate_solver_indices(
            "unconnected-terminal",
            indices,
            self.node_mapping.len() - connected,
        )?;
        std::sync::Arc::make_mut(&mut self.node_mapping)[connected..].copy_from_slice(indices);
        self.rebuild_matrix_indices();
        Ok(())
    }

    /// A copy of the instance whose terminals sit on `nodes`, one distinct
    /// solver node each, in terminal order.
    ///
    /// For a host that evaluates the instance apart from its circuit: with a
    /// row of its own, each terminal's stamp row sums to the current entering
    /// that terminal, even where two terminals share a net or one is grounded.
    pub fn try_with_terminal_nodes(&self, nodes: &[usize]) -> Result<Self, VmError> {
        Self::validate_solver_indices("terminal", nodes, self.node_mapping.len())?;
        let mut copy = self.clone();
        std::sync::Arc::make_mut(&mut copy.node_mapping).copy_from_slice(nodes);
        copy.rebuild_matrix_indices();
        Ok(copy)
    }

    /// Start an operating point's initial-junction load (SPICE's
    /// MODEINITJCT): each named limiter that has never run reads an unknown
    /// previous value, which a built-in limiter answers with its starting
    /// value (`pnjlim` the junction's critical voltage) and a source-defined
    /// one with the proposal. A limiter with history keeps it.
    pub fn begin_initial_junction_limiting(&mut self) {
        self.context
            .begin_initial_junction_limiting(self.facts.named_limiter_slots(&self.model));
    }

    /// Read terminals the device was given a node for as unconnected:
    /// `$port_connected` returns 0 for each, and each keeps its node.
    ///
    /// A hidden terminal that binds a local net to a deck node
    /// (`$analog_node_alias`) trails the module's ports, so the prefix rule
    /// of [`Self::try_set_unconnected_terminal_indices`] cannot express it:
    /// the host gives every terminal a node, the alias whose path names
    /// nothing and a port the card left out a net of the instance's own, and
    /// names those terminals here.
    pub fn try_set_terminals_unconnected(&mut self, terminals: &[usize]) -> Result<(), VmError> {
        if terminals
            .iter()
            .all(|&terminal| self.context.port_connected.get(terminal) == Some(&0))
        {
            return Ok(());
        }
        self.try_update_environment(|context| disconnect_terminals(context, terminals))
    }

    /// Number of branch-current unknowns required by this device's
    /// potential contributions (the engine allocates one extra system
    /// unknown per entry)
    pub fn num_branch_unknowns(&self) -> usize {
        self.model.branch_sources.len()
    }

    /// The ordinals of the branch-current unknowns a `ddt` operand reads,
    /// ascending: each stores flux (an inductance, `V(p, n) <+ ddt(L·I(p,
    /// n))`), and its current is the state that flux keeps.
    pub fn flux_branch_ordinals(&self) -> Vec<usize> {
        let mut ordinals: Vec<usize> = self
            .model
            .stamp_programs
            .iter()
            .flat_map(|stamp| &stamp.reactive_jacobians)
            .filter_map(|jacobian| match jacobian.col_axis {
                crate::codegen::ColumnAxis::Branch(ordinal) => Some(ordinal),
                crate::codegen::ColumnAxis::Node(_) => None,
            })
            .collect();
        ordinals.sort_unstable();
        ordinals.dedup();
        ordinals
    }

    /// Set the circuit node indices allocated for branch-current unknowns
    pub fn set_branch_current_indices(&mut self, indices: &[usize]) {
        self.try_set_branch_current_indices(indices)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' branch-current mapping failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// Checked branch-current unknown mapping update.
    pub fn try_set_branch_current_indices(&mut self, indices: &[usize]) -> Result<(), VmError> {
        Self::validate_solver_indices(
            "branch-current",
            indices,
            self.branch_current_indices.len(),
        )?;
        std::sync::Arc::make_mut(&mut self.branch_current_indices).copy_from_slice(indices);
        self.rebuild_matrix_indices();
        Ok(())
    }

    fn validate_solver_indices(
        kind: &str,
        indices: &[usize],
        expected: usize,
    ) -> Result<(), VmError> {
        if indices.len() != expected {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "{kind} mapping requires exactly {expected} index(es), got {}",
                indices.len()
            )));
        }
        if let Some(position) = indices.iter().position(|index| *index == 0) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "{kind} mapping index {position} resolves to ground"
            )));
        }
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "{kind} mapping contains duplicate solver indices"
            )));
        }
        Ok(())
    }

    /// Re-evaluate instance-static activation conditions (mode guards
    /// peeled from contributions: parameter expressions or variables
    /// derived purely from parameters). A potential contribution whose
    /// guard is false leaves its branch open; a branch driven by no
    /// active potential contribution is forced to zero current.
    #[cfg(feature = "native")]
    fn try_refresh_static_conditions(&mut self) -> Result<(), VmError> {
        if !self.context.analysis_initialized && self.facts.has_initialization {
            return Ok(());
        }
        let model = &self.model;
        let native = self.native_model.as_ref();
        let mut program_active = vec![true; model.stamp_programs.len()];
        let mut branch_active = vec![false; model.branch_sources.len()];
        let has_static_conditions = model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some());

        if has_static_conditions {
            // Static-activation discovery is speculative. Run it on a full
            // context clone so lazy Zi definition freezes and state candidates
            // in assignment expressions cannot leak into accepted state.
            let mut refresh_context = self.context.clone();
            refresh_context.record_task_effects = false;
            let context = &mut refresh_context;
            let mut vm = Vm::new(context);
            // Static-condition entries are postfix programs that read variable
            // slots. The CFG prelude produces dynamic residuals/Jacobians and
            // must wait until the engine requests a numerical evaluation.
            Self::run_variable_assignment_pass(&mut vm, model, native)?;

            for (idx, program) in model.stamp_programs.iter().enumerate() {
                let active = if program.static_condition.is_some() {
                    let condition = Self::run_value_program(
                        &mut vm,
                        program
                            .static_condition
                            .as_ref()
                            .expect("static condition checked above"),
                        native,
                        NativeValueEntry::StaticCondition(idx),
                    )?;
                    Self::finite_result(condition, || format!("static condition {idx}"))? != 0.0
                } else {
                    true
                };
                program_active[idx] = active;
                if active
                    && let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        } else {
            for program in &model.stamp_programs {
                if let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        }

        self.program_active = program_active.into();
        self.sync_fused_program_active();
        self.branch_active = branch_active.into();
        Ok(())
    }

    /// Refresh the fused drivers' byte-addressable activation mirror.
    ///
    /// Static conditions are the only thing that deactivates a contribution,
    /// so the mirror is rebuilt where they are evaluated rather than on every
    /// dispatch.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn sync_fused_program_active(&mut self) {
        self.fused_program_active = self
            .program_active
            .iter()
            .map(|active| u8::from(*active))
            .collect();
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn try_refresh_static_conditions(&mut self) -> Result<(), VmError> {
        if (!self.context.analysis_initialized && self.facts.has_initialization)
            || Self::collecting_browser_models()
        {
            return Ok(());
        }
        let model = &self.model;
        let wasm = self.wasm_jit_model.as_ref();
        let mut program_active = vec![true; model.stamp_programs.len()];
        let mut branch_active = vec![false; model.branch_sources.len()];
        let has_static_conditions = model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some());

        if has_static_conditions {
            let mut refresh_context = self.context.clone();
            refresh_context.record_task_effects = false;
            let context = &mut refresh_context;
            let mut vm = Vm::new(context);
            Self::run_variable_assignment_pass(&mut vm, model, wasm)?;
            for (idx, program) in model.stamp_programs.iter().enumerate() {
                let active = if program.static_condition.is_some() {
                    let condition = Self::run_value_program(
                        &mut vm,
                        program
                            .static_condition
                            .as_ref()
                            .expect("static condition checked above"),
                        wasm,
                        WasmJitExecutableEntry::StaticCondition(idx),
                    )?;
                    Self::finite_result(condition, || format!("static condition {idx}"))? != 0.0
                } else {
                    true
                };
                program_active[idx] = active;
                if active
                    && let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        } else {
            for program in &model.stamp_programs {
                if let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        }
        self.program_active = program_active.into();
        self.sync_fused_program_active();
        self.branch_active = branch_active.into();
        Ok(())
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_static_condition_entry(index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing static-condition entry for stamp {index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_parameter_default_entry(index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing parameter-default entry for parameter {index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_noise_exponent_entry(index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing noise exponent entry for source {index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_stamp_value_entry(index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing stamp-value entry {index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_jacobian_entry(stamp: usize, entry: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing Jacobian entry {stamp}.{entry}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_reactive_jacobian_entry(stamp: usize, entry: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing reactive-Jacobian entry {stamp}.{entry}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_noise_psd_entry(index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing noise PSD entry for source {index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_terminal_pair_current_slot(pair_index: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing terminal-pair current slot {pair_index}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_branch_current_unknown(index: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT missing branch-current unknown {index}; only {available} branch-current unknown(s) available; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_parameter_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT parameter storage has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_param_given_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT parameter-given storage has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_variable_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT variable storage has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_voltage_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT voltage storage has {available} terminal slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn mismatched_native_terminal_context(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT terminal context has {available} terminal slot(s), but compiled image requires exactly {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_internal_voltage_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT internal-voltage storage has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_port_connected_storage(required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT port-connected storage has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(feature = "native")]
    #[cold]
    fn missing_native_runtime_storage(label: &str, required: usize, available: usize) -> VmError {
        VmError::NativeJit(format!(
            "native JIT {label} has {available} slot(s), but compiled image requires {required}; no interpreter fallback"
        ))
    }

    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn try_refresh_static_conditions(&mut self) -> Result<(), VmError> {
        if !self.context.analysis_initialized && self.facts.has_initialization {
            return Ok(());
        }
        let model = &self.model;
        let mut program_active = vec![true; model.stamp_programs.len()];
        let mut branch_active = vec![false; model.branch_sources.len()];

        if model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some())
        {
            let mut refresh_context = self.context.clone();
            refresh_context.record_task_effects = false;
            let context = &mut refresh_context;
            let mut bytecode_vm = Vm::new(context);
            // Static guards may reference instance-static variables (e.g.
            // BSIM4rdsMod derived from the rdsmod parameter); run the
            // evaluation stream once so those variables hold their values.
            // Node voltages are irrelevant to instance-static expressions.
            Self::run_assignment_pass(&mut bytecode_vm, model)?;
            for (idx, program) in model.stamp_programs.iter().enumerate() {
                let active = match &program.static_condition {
                    Some(condition) => {
                        let condition = bytecode_vm.execute(condition)?;
                        Self::finite_result(condition, || format!("static condition {idx}"))? != 0.0
                    }
                    None => true,
                };
                program_active[idx] = active;
                if active
                    && let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        } else {
            // Dynamic-only models need no speculative assignment evaluation.
            for program in &model.stamp_programs {
                if let Some(ordinal) = program.branch_ordinal
                    && ordinal < branch_active.len()
                {
                    branch_active[ordinal] = true;
                }
            }
        }

        self.program_active = program_active.into();
        self.branch_active = branch_active.into();
        Ok(())
    }

    /// Get the circuit node index for an internal node
    pub fn internal_node_index(&self, internal_idx: usize) -> Option<usize> {
        self.internal_node_indices.get(internal_idx).copied()
    }

    /// Get the circuit node index allocated for a branch-current unknown
    pub fn branch_current_index(&self, ordinal: usize) -> Option<usize> {
        self.branch_current_indices.get(ordinal).copied()
    }

    /// Visit indirect equation rows from the latest topology evaluation.
    /// Indices are one-based MNA indices. Disabled equations pin a current.
    pub fn visit_equation_abstols(&self, current_abstol: f64, mut visit: impl FnMut(usize, f64)) {
        for (ordinal, &abstol) in self.branch_equation_abstols.iter().enumerate() {
            if self.model.branch_sources[ordinal].indirect
                && let Some(row) = self.branch_current_index(ordinal)
                && row != 0
            {
                visit(
                    row,
                    if self.branch_active[ordinal] {
                        abstol
                    } else {
                        current_abstol
                    },
                );
            }
        }
    }

    /// Bring the whole named-variable array up to date from the inputs of the
    /// last evaluation, so [`Self::variable`] and [`Self::variables`] can be
    /// read.
    ///
    /// An evaluation computes what the equations need. The named variables a
    /// module declares are a much larger set — on `hisimhv_n5_va`, 25,516 of
    /// 116,906 — and computing all of them inside every Newton iteration to
    /// serve a readback nobody asked for is what this replaces. The observation
    /// pass is that computation, compiled into an image of its own the first
    /// time it is asked for and run here against the context the evaluation
    /// left: same parameters, same voltages, same branch unknowns, same
    /// operator state, same time, so it reproduces the evaluation's values
    /// exactly rather than approximating them.
    ///
    /// It advances no state the evaluation owns, and that is a claim about
    /// what can reach this pass rather than about analog operators in general.
    /// The assignment pass and CFG prelude already share one evaluation.
    /// Observation reuses that evaluation without beginning another stateful
    /// pass: time-dependent operators read accepted history. A limited value is
    /// read as the value proposed to its limiter (see `cfg_observation`), which
    /// is what a limiter returns at a converged point.
    ///
    /// A module the CFG route refused keeps the postfix plan, whose assignment
    /// pass is rooted on the observable set as well as on its entries' reads.
    /// Its evaluation has already published every name, so this returns without
    /// compiling anything and without running anything.
    ///
    /// The cost is one compile per model, then one pass per call. Call it once
    /// after convergence, not inside the loop.
    #[cfg(feature = "native")]
    pub fn observe_variables(&mut self, artifact: &CanonicalIrArtifact) -> Result<(), VmError> {
        self.context.record_task_effects = false;
        if self.native_model.publishes_observable_variables() {
            return Ok(());
        }
        // A limited value is read as the value proposed to its limiter (see
        // `cfg_observation`), so the pass cannot move a limiter's history.
        let observation = Self::try_native_observation_compile(&self.model, artifact)?;
        let context = &mut self.context;
        let mut vm = Vm::new(context);
        Self::run_observation_pass(&mut vm, &self.model, observation.as_ref())
    }

    /// [`Self::observe_variables`] on the browser route: the same pass, in a
    /// module of its own the worker installs when it is first asked for.
    ///
    /// A readback is not an iterate: the pass reads a limited value as the
    /// value proposed to its limiter (see `cfg_observation`), and runs with
    /// limiting bypassed. The solver gets its mode back, on an error as well.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    pub fn observe_variables(&mut self, artifact: &CanonicalIrArtifact) -> Result<(), VmError> {
        self.context.record_task_effects = false;
        Self::validate_observation_artifact(&self.model, artifact)?;
        if self.wasm_jit_model.publishes_observable_variables() {
            return Ok(());
        }
        if self.context.variables.len() < self.model.num_variables {
            self.context.variables.resize(self.model.num_variables, 0.0);
        }
        let solver_mode = std::mem::replace(
            &mut self.context.evaluation_mode,
            crate::vm::VerilogAEvaluationMode::StaticProbe,
        );
        let observed = self
            .wasm_jit_model
            .observe(&self.model, artifact, &mut self.context);
        self.context.evaluation_mode = solver_mode;
        if observed.is_err() {
            // What an earlier pass left in a variable the solve does not
            // carry between evaluations is not its value at this point.
            for (slot, value) in self.context.variables.iter_mut().enumerate() {
                if self
                    .model
                    .event_state_variables
                    .binary_search(&slot)
                    .is_err()
                {
                    *value = f64::NAN;
                }
            }
        }
        observed
    }

    /// [`Self::observe_variables`] on the interpreter route, where there is
    /// nothing to do.
    ///
    /// The interpreter has no liveness filter: it executes every assignment
    /// step of the module on every evaluation, so the array this would publish
    /// is the array the evaluation already left. Running the pass again would
    /// be a second evaluation of the module body for a result that is already
    /// in place.
    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    pub fn observe_variables(&mut self, artifact: &CanonicalIrArtifact) -> Result<(), VmError> {
        Self::validate_observation_artifact(&self.model, artifact)
    }

    /// Refuse an artifact that is not this model's, on the routes that do not
    /// compile one and would otherwise ignore the argument.
    #[cfg(not(feature = "native"))]
    fn validate_observation_artifact(
        model: &CompiledModel,
        artifact: &CanonicalIrArtifact,
    ) -> Result<(), VmError> {
        if artifact.mir.module_name != model.name {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "observation of Verilog-A model '{}' was given the canonical artifact of '{}'",
                model.name, artifact.mir.module_name
            )));
        }
        Ok(())
    }

    /// Read an internal model variable by name (operating-point inspection).
    ///
    /// The value is the array as the last observation left it: an evaluation
    /// publishes only the variables the equations read, so a name that is not
    /// one of those holds whatever [`Self::observe_variables`] last wrote there
    /// — zero if it was never called.
    pub fn variable(&self, name: &str) -> Option<f64> {
        self.variable_at(self.variable_slot(name)?)
    }

    /// The slot [`Self::variable_at`] reads the variable `name` from. It is
    /// the compiled model's, so it stands for as long as the device does.
    pub fn variable_slot(&self, name: &str) -> Option<usize> {
        self.facts.variable_slot(&self.model, name)
    }

    /// [`Self::variable`] by the slot [`Self::variable_slot`] gave.
    pub fn variable_at(&self, slot: usize) -> Option<f64> {
        self.context.variables.get(slot).copied()
    }

    /// [`Self::variable`] as the analog events the latest evaluation ran at
    /// its point left it ([`Self::run_deferred_event_pass`]): the value a
    /// discrete reader sees at the event's instant, while the analog
    /// equations there hold the left limit. The ordinary value where no event
    /// ran.
    pub fn variable_after_events(&self, name: &str) -> Option<f64> {
        self.variable_after_events_at(self.variable_slot(name)?)
    }

    /// Read a prebound variable after the candidate's events.
    pub fn variable_after_events_at(&self, idx: usize) -> Option<f64> {
        self.context
            .event_lane_value(idx)
            .or_else(|| self.context.variables.get(idx).copied())
    }

    /// Assignment notifications with an evaluation-local group identity.
    /// Members of one whole-array source assignment share a group and must be
    /// delivered together before digital processes resume.
    pub fn analog_assignment_occurrence_groups(
        &self,
    ) -> Result<impl Iterator<Item = (&str, u32, u32)>, VmError> {
        Ok(self
            .analog_assignment_occurrence_slots(0)?
            .map(|(slot, counter, group)| {
                (self.model.variable_names[slot].as_str(), counter, group)
            }))
    }

    /// A suffix of the current candidate journal, indexed by the same
    /// counter storage slots as [`Self::variable_slot`].
    #[doc(hidden)]
    pub fn analog_assignment_occurrence_slots(
        &self,
        start: usize,
    ) -> Result<impl ExactSizeIterator<Item = (usize, u32, u32)> + '_, VmError> {
        let records = self
            .context
            .analog_occurrences
            .as_ref()
            .map(|journal| journal.records())
            .transpose()?
            .unwrap_or(&[]);
        let suffix = records.get(start..).ok_or_else(|| {
            VmError::InvalidRuntimeOperation("analog assignment prefix was discarded".into())
        })?;
        Ok(suffix.iter().map(|r| (r.variable, r.counter, r.group)))
    }

    /// Iterate (name, value) over all internal model variables, as the last
    /// observation left them ([`Self::variable`]).
    pub fn variables(&self) -> impl Iterator<Item = (&str, f64)> {
        self.model
            .variable_names
            .iter()
            .map(|n| n.as_str())
            .zip(self.context.variables.iter().copied())
    }

    /// Build mapped RHS stamp rows for each stamp program.
    ///
    /// Returns one entry per stamp program; each program entry contains
    /// `(node_index, sign)` pairs for non-ground RHS rows.
    pub fn mapped_rhs_rows(&self) -> Vec<Vec<(usize, f64)>> {
        self.matrix_indices
            .rhs
            .iter()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.node.map(|node| (node, entry.sign)))
                    .collect()
            })
            .collect()
    }

    /// Build mapped Jacobian matrix locations for each stamp program.
    ///
    /// Returns one entry per stamp program; each program entry contains
    /// `(row, col)` locations for each Jacobian program where `None` means ground.
    pub fn mapped_jacobian_locations(&self) -> Vec<Vec<(Option<usize>, Option<usize>)>> {
        self.matrix_indices
            .jacobian
            .iter()
            .map(|entries| entries.iter().map(|entry| (entry.row, entry.col)).collect())
            .collect()
    }

    /// Mapped `(row, col)` locations of the structural coupling each source
    /// branch stamps: its current into both KCL rows and, unless an indirect
    /// contribution owns its row, both node voltages into its branch row.
    pub fn mapped_branch_incidence(&self) -> Vec<(Option<usize>, Option<usize>)> {
        let mut locations = Vec::new();
        for (ordinal, source) in self.model.branch_sources.iter().enumerate() {
            let branch = self.stamp_index_to_node(&StampIndex::Branch(ordinal));
            for endpoint in [&source.pos, &source.neg] {
                let node = self.stamp_index_to_node(endpoint);
                locations.push((node, branch));
                if !source.indirect {
                    locations.push((branch, node));
                }
            }
        }
        locations
    }

    /// The mapped rows into which an equation of `artifact`'s MIR that is not
    /// a sum of `ddt()` terms (`MirModel::equation_stores_only_charge`)
    /// stamps, directly or through its source branch's coupling: the rows a
    /// DC evaluation can reach.
    ///
    /// `None` when the MIR's nodes do not line up with this model's terminals
    /// and internal nodes, so the answer would be a guess.
    pub fn mapped_dc_equation_rows(&self, artifact: &CanonicalIrArtifact) -> Option<Vec<usize>> {
        let mir = &artifact.mir;
        let externals = mir.nodes.iter().filter(|node| node.is_external).count();
        if externals != self.model.num_terminals
            || mir.nodes.len() - externals != self.model.internal_nodes
            || mir
                .nodes
                .iter()
                .enumerate()
                .any(|(index, node)| usize::from(node.id) != index)
        {
            return None;
        }
        let (mut terminal, mut internal) = (0, 0);
        let index: Vec<StampIndex> = mir
            .nodes
            .iter()
            .map(|node| {
                if node.is_external {
                    terminal += 1;
                    StampIndex::Terminal(terminal - 1)
                } else {
                    internal += 1;
                    StampIndex::Internal(internal - 1)
                }
            })
            .collect();
        let mut rows = Vec::new();
        for equation in &mir.equations {
            if mir.equation_stores_only_charge(equation) {
                continue;
            }
            for node in [equation.branch.pos_node, equation.branch.neg_node]
                .into_iter()
                .flatten()
            {
                rows.extend(
                    index
                        .get(usize::from(node))
                        .and_then(|index| self.stamp_index_to_node(index)),
                );
            }
        }
        Some(rows)
    }

    /// The Jacobian entries of each stamp program that the compiled code can
    /// find other than zero, where it names them.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn nonzero_jacobians(&self) -> Option<&[Vec<usize>]> {
        #[cfg(feature = "native")]
        return self.native_model.nonzero_jacobians();
        #[cfg(not(feature = "native"))]
        return Some(self.wasm_jit_model.nonzero_jacobians());
    }

    /// The entries and sources `jacobian` and `rhs` map, as a stamp by
    /// compiled code visits them.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn stamp_plan(&self, jacobian: &[Vec<JacobianIndex>], rhs: &[Vec<RhsIndex>]) -> StampPlan {
        let mut programs = Vec::with_capacity(jacobian.len());
        let (mut entries, mut sources) = (Vec::new(), Vec::new());
        let mut first = 0;
        for (index, program) in self.model.stamp_programs.iter().enumerate() {
            let (first_entry, first_source) = (entries.len(), sources.len());
            let mut plan = |entry: &JacobianIndex| {
                entries.push(PlannedEntry {
                    value: first + entry.jacobian_idx,
                    place: entry.row.zip(entry.col),
                    axis: program.jacobian_programs[entry.jacobian_idx].col_axis,
                    sign: entry.sign,
                    jacobian_idx: entry.jacobian_idx,
                });
            };
            match self.nonzero_jacobians() {
                Some(nonzero) => nonzero[index]
                    .iter()
                    .for_each(|&entry| plan(&jacobian[index][entry])),
                None => jacobian[index].iter().for_each(plan),
            }
            sources.extend(
                rhs[index]
                    .iter()
                    .filter_map(|entry| Some((entry.node?, entry.sign))),
            );
            programs.push(PlannedProgram {
                entries: first_entry..entries.len(),
                sources: first_source..sources.len(),
                current_pair: program
                    .branch_ordinal
                    .is_none()
                    .then(|| Self::infer_current_terminal_pair(program))
                    .flatten(),
                is_current: program.branch_ordinal.is_none(),
                is_residual: program.branch_ordinal.is_none() || program.indirect,
            });
            first += program.jacobian_programs.len();
        }
        StampPlan {
            programs: programs.into(),
            entries: entries.into(),
            sources: sources.into(),
        }
    }

    /// The first value of the last evaluation by compiled code that a stamp
    /// reads and that is not finite, as the error that names it.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    #[cold]
    #[inline(never)]
    fn refuse_non_finite_stamp(&self, jacobians: &[f64]) -> Result<(), VmError> {
        let plan = &self.matrix_indices.stamped;
        for (index, program) in plan.programs.iter().enumerate() {
            if self.fused_program_active[index] == 0 {
                continue;
            }
            Self::finite_stamp_value(
                self.context.currents[index],
                &self.model,
                index,
                None,
                "contribution",
            )?;
            for entry in &plan.entries[program.entries.clone()] {
                Self::finite_stamp_value(
                    jacobians[entry.value],
                    &self.model,
                    index,
                    Some(entry.jacobian_idx),
                    "Jacobian",
                )?;
            }
        }
        Ok(())
    }

    /// Recompute cached matrix/RHS node mappings after topology changes.
    fn rebuild_matrix_indices(&mut self) {
        let mut rhs = vec![Vec::new(); self.model.stamp_programs.len()];
        let mut jacobian = vec![Vec::new(); self.model.stamp_programs.len()];
        let mut reactive = vec![Vec::new(); self.model.stamp_programs.len()];

        let map_entries = |entries: &[crate::codegen::JacobianEntry], program_idx: usize| {
            entries
                .iter()
                .enumerate()
                .map(|(jacobian_idx, jac_entry)| JacobianIndex {
                    row: Self::index_to_node(
                        &jac_entry.row,
                        &self.node_mapping,
                        &self.internal_node_indices,
                        &self.branch_current_indices,
                    ),
                    col: Self::index_to_node(
                        &jac_entry.col,
                        &self.node_mapping,
                        &self.internal_node_indices,
                        &self.branch_current_indices,
                    ),
                    program_idx,
                    jacobian_idx,
                    sign: jac_entry.sign,
                })
                .collect::<Vec<_>>()
        };

        for (program_idx, program) in self.model.stamp_programs.iter().enumerate() {
            rhs[program_idx] = program
                .stamp_locations
                .iter()
                .map(|loc| RhsIndex {
                    node: Self::index_to_node(
                        &loc.row,
                        &self.node_mapping,
                        &self.internal_node_indices,
                        &self.branch_current_indices,
                    ),
                    sign: loc.sign,
                    program_idx,
                })
                .collect();

            jacobian[program_idx] = map_entries(&program.jacobian_programs, program_idx);
            reactive[program_idx] = map_entries(&program.reactive_jacobians, program_idx);
        }

        let node = |index: &StampIndex| {
            Self::index_to_node(
                index,
                &self.node_mapping,
                &self.internal_node_indices,
                &self.branch_current_indices,
            )
        };
        let self_shorted_switches = self
            .model
            .shorting_switches
            .iter()
            .filter(|switch| node(&switch.pos) == node(&switch.neg))
            .filter_map(|switch| Some((node(&switch.state)?, switch.kind)))
            .collect();
        #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
        let stamped = self.stamp_plan(&jacobian, &rhs);
        self.matrix_indices = std::sync::Arc::new(MatrixIndices {
            jacobian,
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            stamped,
            reactive,
            rhs,
            self_shorted_switches,
        });
    }

    /// Stamp the reactive (charge/flux) Jacobian dQ/dx.
    ///
    /// AC analysis multiplies these entries by the angular frequency and
    /// adds them to the imaginary part of the system matrix: capacitances
    /// for current contributions, inductive terms on the branch rows of
    /// potential contributions.
    pub fn stamp_reactive<M>(&mut self, circuit_voltages: &[f64], mut matrix_add: M)
    where
        M: FnMut(usize, usize, f64),
    {
        if let Err(err) = self.try_stamp_reactive(circuit_voltages, &mut matrix_add) {
            panic!(
                "Verilog-A device '{}' model '{}' reactive stamping failed: {}",
                self.name, self.model.name, err
            );
        }
    }

    /// Checked reactive stamping path for callers that can report Verilog-A
    /// runtime diagnostics instead of unwinding. A rejected stamp publishes
    /// no matrix entries, including when a later derivative is nonfinite.
    pub fn try_stamp_reactive<M>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64),
    {
        StampScratch::with(|scratch| {
            self.collect_reactive(circuit_voltages, &mut scratch.matrix)?;
            scratch.publish(matrix_add, |_, _| {});
            Ok(())
        })
    }

    fn collect_reactive(
        &mut self,
        circuit_voltages: &[f64],
        matrix: &mut Vec<(usize, usize, f64)>,
    ) -> Result<(), VmError> {
        // Separate the calls when a sum of charges can lose a small term to
        // cancellation, or a derivative flows through an assignment. A nonlinear
        // use such as sin(ddt(V(p))) has no Q but still has a linear s term.
        // Measure the entire row once, including any direct terms. This API
        // also serves callers outside AC analysis and models without a proof.
        if self.needs_reactive_replay
            || (!self.one_step_dae_split_safe && !self.dynamic_charge_slots.is_empty())
        {
            return self.measure_small_signal::<false, _>(
                circuit_voltages,
                |layout, base, run, transfer| {
                    for (entry, value) in
                        crate::small_signal::SmallSignalDynamics::reactive(&base, run, transfer)?
                    {
                        let (row, col) = layout.positions[entry];
                        let value = Self::finite_result(value, || {
                            format!("reactive Jacobian {row}:{col}")
                        })?;
                        matrix.push((row, col, value));
                    }
                    Ok(())
                },
            );
        }
        self.try_update_all_voltages(circuit_voltages)?;
        // A direct charge read can be the first operation after switching
        // analysis. Run the same declaration and analog initial phases as
        // measure_small_signal before reading any charge coefficient.
        self.try_initialize_analysis()?;
        // Reactive stamping is a small-signal surface. It must never advance
        // Newton limiter history or replace the convergence result produced
        // by the nonlinear value pass.
        self.begin_observation(crate::vm::VerilogAEvaluationMode::SmallSignal);

        let context = &mut self.context;
        let model = &self.model;
        let matrix_indices = &self.matrix_indices;
        let program_active = &self.program_active;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();

        #[cfg(feature = "native")]
        let dependencies = &native.jacobian_dependencies;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let dependencies = &wasm.jacobian_dependencies;
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        let dependencies = self
            .facts
            .jacobian_dependencies
            .get_or_init(|| linear::JacobianDependencies::for_vm(model));
        let coefficients = dependencies.prepare(true, &mut self.jacobian_cache, context);

        context.clear_currents();

        let mut vm = Vm::new(context);
        Self::run_assignment_pass(
            &mut vm,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;

        let m = vm.context.multiplicity;
        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            if !program_active.get(program_idx).copied().unwrap_or(true) {
                continue;
            }
            // Charge of m parallel copies scales the same way as current
            let scale = if program.branch_ordinal.is_none() {
                m
            } else {
                1.0
            };

            for entry in &matrix_indices.reactive[program_idx] {
                let model_entry = &program.reactive_jacobians[entry.jacobian_idx];
                let deriv = coefficients.derivative(program_idx, entry.jacobian_idx, || {
                    Self::run_value_program(
                        &mut vm,
                        &model_entry.program,
                        #[cfg(feature = "native")]
                        native,
                        #[cfg(feature = "native")]
                        NativeValueEntry::ReactiveJacobian {
                            stamp: program_idx,
                            entry: entry.jacobian_idx,
                        },
                        #[cfg(all(
                            not(feature = "native"),
                            feature = "wasm-jit",
                            target_arch = "wasm32"
                        ))]
                        wasm,
                        #[cfg(all(
                            not(feature = "native"),
                            feature = "wasm-jit",
                            target_arch = "wasm32"
                        ))]
                        WasmJitExecutableEntry::ReactiveJacobian {
                            stamp: program_idx,
                            entry: entry.jacobian_idx,
                        },
                    )
                })?;
                let deriv = Self::finite_result(deriv * scale, || {
                    format!("reactive Jacobian {}:{}", program_idx, entry.jacobian_idx)
                })?;
                if deriv != 0.0
                    && let (Some(row), Some(col)) = (entry.row, entry.col)
                {
                    matrix.push((row, col, entry.sign * deriv));
                }
            }
        }
        Ok(())
    }

    /// This instance's small-signal admittance at `circuit_voltages`, measured
    /// once from the compiled model; see [`crate::small_signal`].
    ///
    /// The operating point is established as a stamp establishes it, then the
    /// same compiled assignment pass and Jacobian entries the large-signal
    /// stamp runs are evaluated with every operator action cut: once with the
    /// cuts held at zero, then once per transfer class (or once per cut for a
    /// module whose operators feed each other). The result stamps `Y(jω)` at
    /// any frequency with closed forms only. No transient history is advanced,
    /// and the instance is left at its operating-point evaluation.
    ///
    /// Requires an AC or noise analysis type: `analysis("ac")` and
    /// `analysis("noise")` read what that type says.
    pub fn try_small_signal_model(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<crate::small_signal::SmallSignalModel, VmError> {
        if !matches!(self.context.analysis_type, 1 | 3) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "complex small-signal stamping requires AC or noise analysis, got analysis type {}",
                self.context.analysis_type
            )));
        }
        self.measure_small_signal::<false, _>(circuit_voltages, |layout, base, run, transfer| {
            let dynamics = crate::small_signal::SmallSignalDynamics::measure(&base, run, transfer)?;
            crate::small_signal::SmallSignalModel::assemble(
                layout.positions,
                base.entries,
                dynamics,
            )
        })
    }

    /// Establish the operating point at `circuit_voltages` and hand `measure`
    /// the entry layout, the zero-seed run, a runner for further seeds and
    /// the transfer of each cut. The instance is left at its operating-point
    /// evaluation whatever `measure` returns.
    /// Only a descriptor groups entries by equation. Ordinary AC and noise
    /// take ownership of the positions and values for the whole sweep.
    fn measure_small_signal<const DESCRIPTOR: bool, T>(
        &mut self,
        circuit_voltages: &[f64],
        measure: impl FnOnce(
            SmallSignalLayout,
            crate::small_signal::Run,
            &mut dyn FnMut(crate::small_signal::Seed) -> Result<crate::small_signal::Run, VmError>,
            &dyn Fn(crate::small_signal::Cut) -> Result<crate::small_signal::Transfer, VmError>,
        ) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        use crate::small_signal::{Replay, Run, Seed, Transfer};

        self.try_update_all_voltages(circuit_voltages)?;
        // Declarations (including parameter arrays) belong to every seed,
        // even if this is the first evaluation after changing analysis.
        self.try_initialize_analysis()?;
        // Every run starts from the pre-pass image, as one evaluation of the
        // operating point would: a self-referential or event-state assignment
        // runs once per run, never twice.
        let variable_seed = self.context.variables.clone();
        let probe_slot = crate::ir::cut_probe_slot(&self.model.variable_names);
        let direct = !self.model.has_ddx
            && self.model.row_charges.is_none()
            && self.context.periodic_frame.is_none();
        let low_slot = crate::ir::cut_scale_slot(&self.model.variable_names).filter(|_| direct);
        let mode = crate::vm::VerilogAEvaluationMode::SmallSignal;
        if let Err(error) = self.try_evaluate_with_task_recording(mode, false) {
            // A shadow assignment may overflow even though its physical
            // operand and bias are finite. Retry the bias without solver
            // directions. Invalid primal operands still fail this pass.
            let Some(slot) = probe_slot.filter(|_| {
                low_slot.is_some() && matches!(error, VmError::InvalidNumericResult(_))
            }) else {
                return Err(error);
            };
            self.context.variables.clone_from(&variable_seed);
            self.context.variables[slot] = 1.;
            let bias = self.try_evaluate_with_task_recording(mode, false);
            self.context.variables[slot] = 0.;
            bias?;
        }
        let operating_point = self.context.variables.clone();

        let mut structural = Vec::with_capacity(self.model.branch_sources.len().saturating_mul(4));
        Self::buffer_structural_branches(
            &self.model,
            &self.branch_active,
            &self.node_mapping,
            &self.internal_node_indices,
            &self.branch_current_indices,
            &self.matrix_indices.self_shorted_switches,
            &self.context.variables,
            &mut structural,
            self.context.multiplicity,
        );
        // Count the positioned entries once. A sweep retains this allocation
        // per device, and many Jacobians map one or both indices to ground.
        let positioned = self
            .matrix_indices
            .jacobian
            .iter()
            .enumerate()
            .filter(|(index, _)| self.program_active.get(*index).copied().unwrap_or(true))
            .flat_map(|(_, entries)| entries)
            .filter_map(|entry| Some((entry.row?, entry.col?, entry)));
        let entry_count = structural.len() + positioned.clone().count();
        let mut layout = SmallSignalLayout {
            positions: Vec::with_capacity(entry_count),
            keys: Vec::with_capacity(if DESCRIPTOR { entry_count } else { 0 }),
        };
        let mut structural_values = Vec::with_capacity(structural.len());
        for (index, (row, col, value)) in structural.into_iter().enumerate() {
            layout.positions.push((row, col));
            structural_values.push(value);
            if DESCRIPTOR {
                layout.keys.push((usize::MAX, index, 0));
            }
        }
        for (row, col, entry) in positioned {
            layout.positions.push((row, col));
            if DESCRIPTOR {
                // The row's kind in the top two bits, so the key is
                // one number on a 32-bit build as on a 64-bit one.
                const KIND: u32 = usize::BITS - 2;
                let program = &self.model.stamp_programs[entry.program_idx];
                let model_row = match program.jacobian_programs[entry.jacobian_idx].row {
                    StampIndex::Terminal(index) => index,
                    StampIndex::Internal(index) => (1 << KIND) | index,
                    StampIndex::Branch(index) => (2 << KIND) | index,
                    StampIndex::Ground => 3 << KIND,
                };
                layout
                    .keys
                    .push((entry.program_idx, model_row, entry.sign.to_bits()));
            }
        }

        let capture = self.needs_filter_readbacks();
        let mut replay = Replay::default();
        let mut stack = Vec::new();
        let mut run = |device: &mut Self, seed: Seed, isolate: bool| -> Result<Run, VmError> {
            device.context.variables.clone_from(&variable_seed);
            device.context.begin_stateful_evaluation_with_tasks(false);
            if let Some(slot) = probe_slot {
                device.context.variables[slot] = f64::from(isolate);
            }
            if let (Some(slot), Some(scale)) = (low_slot, seed.physical_scale()) {
                device.context.variables[slot] = scale;
            }
            let zero = matches!(seed, Seed::Zero);
            device.context.small_signal_tape = Some(replay.begin(seed));
            let entries =
                Self::run_small_signal_entries(device, &structural_values, entry_count, &mut stack);
            let mut tape = *device
                .context
                .small_signal_tape
                .take()
                .expect("the tape stays installed for the run");
            replay.finish(&mut tape);
            let entries = entries?;
            if let Some(error) = tape.error {
                return Err(error);
            }
            use crate::small_signal::DirectProducts;
            let scalable_inputs = if !zero || !direct {
                None
            } else if low_slot.is_some() {
                Some(
                    if tape.cuts.iter().any(|(_, v)| !v.is_normal())
                        || (!tape.cuts.is_empty() && !device.facts.parallel_charges(&device.model))
                    {
                        device.direct_products(
                            low_slot,
                            structural_values.len(),
                            &tape.cuts,
                            entries.len(),
                        )
                    } else {
                        DirectProducts::Inputs(Vec::new())
                    },
                )
            } else if probe_slot.is_none()
                && tape.weighted_charges()
                && let flat @ DirectProducts::Flat(_) =
                    device.direct_products(None, structural_values.len(), &tape.cuts, entries.len())
            {
                Some(flat)
            } else {
                None
            };
            Ok(Run {
                entries,
                tape,
                probe_origin: Default::default(),
                scalable_inputs,
            })
        };
        let measured = (|| {
            if capture {
                run(self, Seed::Readback, false)?;
            }
            let mut base = run(self, Seed::Zero, false)?;
            let laplace = self.context.laplace_filters.clone();
            let zi = self.context.zi_filters.clone();
            if probe_slot.is_some() && !base.tape.cuts.is_empty() {
                // First-order Jacobians are homogeneous in their physical
                // directions and cut outputs. With both off we can skip an
                // entire evaluation. Structural stamps, periodic site seeds,
                // row-integrated charges and readbacks have other inputs.
                if structural_values.is_empty()
                    && !self.model.has_ddx
                    && self.model.row_charges.is_none()
                    && self.context.periodic_frame.is_none()
                {
                    base.probe_origin = crate::small_signal::ProbeOrigin::Zero;
                } else {
                    // Use the same excitation for both ends of the difference.
                    // The physical zero-cut run still supplies G and the true
                    // direct inputs to each operator.
                    let origin = run(self, Seed::Isolated, true)?;
                    origin.check_layout(&base)?;
                    if !origin.is_finite() {
                        return Err(VmError::InvalidNumericResult(
                            "non-finite isolated AC reference".into(),
                        ));
                    }
                    base.probe_origin =
                        crate::small_signal::ProbeOrigin::Isolated(Box::new(origin));
                }
            }
            measure(
                layout,
                base,
                &mut |seed| run(&mut *self, seed, true),
                &|cut| Transfer::freeze(cut, &laplace, &zi),
            )
        })();
        self.context.small_signal_tape = None;
        self.context.variables.clone_from(&operating_point);
        measured
    }

    fn needs_filter_readbacks(&self) -> bool {
        self.model.has_ddx
            && !(self.context.delay_buffers.is_empty()
                && self.context.laplace_filters.is_empty()
                && self.context.zi_filters.is_empty())
    }

    /// One run of the compiled assignment pass and every positioned Jacobian
    /// entry, scaled and signed as the stamp scales and signs them, after the
    /// instance's structural entries.
    fn run_small_signal_entries(
        device: &mut Self,
        structural: &[f64],
        entry_count: usize,
        stack: &mut Vec<f64>,
    ) -> Result<Vec<f64>, VmError> {
        let model = &device.model;
        let matrix_indices = &device.matrix_indices;
        let program_active = &device.program_active;
        #[cfg(feature = "native")]
        let native = device.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = device.wasm_jit_model.as_ref();
        let mut vm = Vm::new(&mut device.context);
        vm.stack = std::mem::take(stack);
        Self::run_assignment_pass(
            &mut vm,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        if let Some(tape) = vm.context.small_signal_tape.as_deref_mut() {
            tape.finish_entry(true);
        }
        let multiplicity = vm.context.multiplicity;
        let mut entries = Vec::with_capacity(entry_count);
        entries.extend_from_slice(structural);
        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            if !program_active.get(program_idx).copied().unwrap_or(true) {
                continue;
            }
            let scale = if program.branch_ordinal.is_none() {
                multiplicity
            } else {
                1.0
            };
            // rebuild_matrix_indices maps every program once, including
            // unpositioned entries. Execute each one to retain the cut order.
            for mapped in &matrix_indices.jacobian[program_idx] {
                let value = Self::run_value_program(
                    &mut vm,
                    &program.jacobian_programs[mapped.jacobian_idx].program,
                    #[cfg(feature = "native")]
                    native,
                    #[cfg(feature = "native")]
                    NativeValueEntry::Jacobian {
                        stamp: program_idx,
                        entry: mapped.jacobian_idx,
                    },
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    wasm,
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    WasmJitExecutableEntry::Jacobian {
                        stamp: program_idx,
                        entry: mapped.jacobian_idx,
                    },
                )?;
                if let Some(tape) = vm.context.small_signal_tape.as_deref_mut() {
                    tape.finish_entry(false);
                }
                if mapped.row.is_some() && mapped.col.is_some() {
                    entries.push(value * mapped.sign * scale);
                }
            }
        }
        if let Some(tape) = vm.context.small_signal_tape.as_deref_mut() {
            tape.finish_matrix(|| device.facts.parallel_charges(model));
        }
        vm.stack.clear();
        *stack = vm.stack;
        Ok(entries)
    }

    /// Stamp the complete complex small-signal Jacobian for AC or noise at
    /// one frequency: the linearization of [`Self::try_small_signal_model`],
    /// stamped there.
    pub fn try_stamp_small_signal_complex<M>(
        &mut self,
        circuit_voltages: &[f64],
        frequency_hz: f64,
        matrix_add: M,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64, f64),
    {
        if !matches!(self.context.analysis_type, 1 | 3) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "complex small-signal stamping requires AC or noise analysis, got analysis type {}",
                self.context.analysis_type
            )));
        }
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "small-signal frequency must be finite and nonnegative, got {frequency_hz}"
            )));
        }
        self.try_small_signal_model(circuit_voltages)?
            .stamp(frequency_hz, matrix_add)
    }

    /// The exact `G + sC` descriptor of this instance's small-signal response
    /// at `circuit_voltages`, for pole-zero analysis.
    ///
    /// Measured as [`Self::try_small_signal_model`] measures the admittance,
    /// from the same compiled entries. Each `laplace_*` filter, each `idt`
    /// and each `ddt` of an input that already carries `s` becomes explicit
    /// descriptor states instead of a transfer at one frequency, so reducing
    /// the states out at `s = jω` reproduces the complex stamp at every
    /// frequency. No transient history is advanced.
    ///
    /// Requires an AC or noise analysis type, as the complex stamp does.
    /// Refuses with [`VmError::NonRationalOperator`] when
    /// a delay, a sampled filter or a nonstationary or discontinuous
    /// `idtmod` prevents an exact local realization, and with
    /// [`VmError::InconsistentDescriptor`] when the linearization has no
    /// single realization.
    pub fn try_small_signal_descriptor(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<crate::vm::SmallSignalDescriptor, VmError> {
        self.measure_pz_descriptor(circuit_voltages, None)
            .map(|(descriptor, _)| descriptor)
    }

    fn measure_pz_descriptor(
        &mut self,
        circuit_voltages: &[f64],
        method: Option<PzMethod>,
    ) -> Result<(crate::vm::SmallSignalDescriptor, Vec<PzOperator>), VmError> {
        use crate::small_signal::{Calls, Place, SmallSignalDynamics};
        use crate::vm::DescriptorIndex;

        if !matches!(self.context.analysis_type, 1 | 3) {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "a small-signal descriptor requires AC or noise analysis, got analysis type {}",
                self.context.analysis_type
            )));
        }
        let blockers = self.small_signal_descriptor_blockers();
        if method.is_none()
            && let Some(&blocker) = blockers.iter().find(|&&op| op != crate::vm::IDTMOD)
        {
            return Err(VmError::NonRationalOperator(blocker));
        }
        self.measure_small_signal::<true, _>(circuit_voltages, |layout, base, run, transfer| {
            if blockers.contains(&crate::vm::IDTMOD) {
                base.tape.check_circular_linearization()?;
            }
            let place = |entry: usize| {
                let (row, col) = layout.positions[entry];
                Some(Place {
                    row: DescriptorIndex::Circuit(row),
                    col: DescriptorIndex::Circuit(col),
                    key: layout.keys[entry],
                })
            };
            if let Some(method) = method {
                let calls = Calls::measure(&base, run, transfer)?;
                return calls.realize_study(&base.entries, place, method);
            }
            let dynamics = SmallSignalDynamics::measure(&base, &mut *run, transfer)?;
            if let Some(descriptor) = dynamics.capacitive(&base.entries, place, &[]) {
                return Ok((descriptor?, Vec::new()));
            }
            Ok((
                Calls::measure(&base, run, transfer)?.realize(&base.entries, place, &[])?,
                Vec::new(),
            ))
        })
    }

    /// Update terminal voltages from circuit solution
    ///
    /// Called before evaluating device equations.
    pub fn update_voltages(&mut self, circuit_voltages: &[f64]) {
        self.try_update_voltages(circuit_voltages)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' terminal voltage update failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// Checked terminal voltage update from circuit solution.
    pub fn try_update_voltages(&mut self, circuit_voltages: &[f64]) -> Result<(), VmError> {
        self.context.numerical_evaluation_valid = false;
        for (terminal, &node) in self.node_mapping.iter().enumerate() {
            if terminal < self.context.voltages.len() {
                let v =
                    Self::solution_value(circuit_voltages, node, "missing terminal solution slot")?;
                self.context.voltages[terminal] = v;
            }
        }
        Ok(())
    }

    /// Update both terminal and internal node voltages from circuit solution
    ///
    /// This is the full-featured method for solver integration.
    pub fn update_all_voltages(&mut self, circuit_voltages: &[f64]) {
        self.try_update_all_voltages(circuit_voltages)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' solution update failed: {}",
                    self.name, self.model.name, err
                )
            });
    }

    /// Checked update of terminals, internal nodes, and branch-current
    /// unknowns from a circuit solution.
    pub fn try_update_all_voltages(&mut self, circuit_voltages: &[f64]) -> Result<(), VmError> {
        // Update terminal voltages
        self.try_update_voltages(circuit_voltages)?;

        // Update internal node voltages
        for (internal_idx, &circuit_node) in self.internal_node_indices.iter().enumerate() {
            if internal_idx < self.context.internal_voltages.len() {
                let v = Self::solution_value(
                    circuit_voltages,
                    circuit_node,
                    "missing internal-node solution slot",
                )?;
                self.context.internal_voltages[internal_idx] = v;
            }
        }

        // Update branch-current unknown values
        for (ordinal, &circuit_node) in self.branch_current_indices.iter().enumerate() {
            if ordinal < self.context.branch_current_values.len() {
                let v = Self::solution_value(
                    circuit_voltages,
                    circuit_node,
                    "missing branch-current solution slot",
                )?;
                self.context.branch_current_values[ordinal] = v;
            }
        }
        Ok(())
    }

    fn solution_value(
        circuit_voltages: &[f64],
        circuit_node: usize,
        missing_message: &'static str,
    ) -> Result<f64, VmError> {
        if circuit_node == 0 {
            Ok(0.0)
        } else {
            circuit_voltages
                .get(circuit_node - 1)
                .copied()
                .ok_or(VmError::InvalidInstruction(missing_message))
        }
    }

    /// Evaluate the device: compute branch current
    ///
    /// Returns the current for each branch equation. Native builds require
    /// complete assignment and stamp-value entry points; non-native builds run
    /// the bytecode programs.
    pub fn evaluate(&mut self) -> Vec<f64> {
        self.try_evaluate().unwrap_or_else(|err| {
            panic!(
                "Verilog-A device '{}' model '{}' evaluation failed: {}",
                self.name, self.model.name, err
            )
        })
    }

    /// Checked evaluation path for callers that can surface runtime model
    /// errors as diagnostics instead of panicking.
    pub fn try_evaluate(&mut self) -> Result<Vec<f64>, VmError> {
        let mode =
            crate::vm::VerilogAEvaluationMode::default_for_analysis(self.context.analysis_type);
        self.try_evaluate_with_mode(mode)
    }

    /// Evaluate with an explicit limiter policy. Static probes and
    /// small-signal analyses bypass named limiter history.
    pub fn try_evaluate_with_mode(
        &mut self,
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<Vec<f64>, VmError> {
        if !mode.dynamic_operators_enabled() {
            let mut observation = self.clone();
            let values = observation.try_evaluate_with_task_recording(mode, false)?;
            observation.validate_discontinuity_state()?;
            return Ok(values);
        }
        let result = if self.digital_event_rounds.is_some() && !self.takes_time_step() {
            self.try_initialize_analysis().and_then(|()| {
                self.evaluate_initial_rounds(|pass| {
                    pass.try_evaluate_with_task_recording(mode, true)
                })
            })
        } else {
            self.try_evaluate_with_task_recording(mode, true)
                .and_then(|values| {
                    self.run_deferred_event_pass(|pass| {
                        pass.try_evaluate_with_task_recording(mode, true).map(drop)
                    })?;
                    self.validate_discontinuity_state()?;
                    Ok(values)
                })
        };
        self.context.numerical_evaluation_valid = result.is_ok();
        if result.is_err() {
            self.context.invalidate_task_candidate();
        }
        result
    }

    fn try_evaluate_with_task_recording(
        &mut self,
        mode: crate::vm::VerilogAEvaluationMode,
        record_tasks: bool,
    ) -> Result<Vec<f64>, VmError> {
        self.try_initialize_analysis()?;
        #[cfg(feature = "native")]
        if self.native_model.evaluation_kernel_is_eligible() {
            return self.try_evaluate_native_kernel(mode, record_tasks);
        }

        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        if self.wasm_jit_model.evaluation_kernel_is_eligible() {
            return self.try_evaluate_wasm_kernel(mode, record_tasks);
        }

        self.begin_evaluation_with_tasks(mode, record_tasks);
        self.context.clear_currents();
        // Pre-reserve so the currents pointer stays stable while native
        // snapshots reference it across pushes
        self.context
            .currents
            .reserve(self.model.stamp_programs.len());

        let program_active = &self.program_active;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();
        let context = &mut self.context;
        let mut vm = Vm::new(context);
        Self::run_assignment_pass(
            &mut vm,
            &self.model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        let mut currents = Vec::with_capacity(self.model.stamp_programs.len());

        for (program_idx, program) in self.model.stamp_programs.iter().enumerate() {
            if !program_active.get(program_idx).copied().unwrap_or(true) {
                currents.push(0.0);
                vm.context.currents.push(0.0);
                continue;
            }
            let value = Self::run_value_program(
                &mut vm,
                &program.value_program,
                #[cfg(feature = "native")]
                native,
                #[cfg(feature = "native")]
                NativeValueEntry::StampValue(program_idx),
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                WasmJitExecutableEntry::StampValue(program_idx),
            )?;
            let value = Self::finite_result(value, || {
                format!(
                    "{} during device evaluation",
                    self.model.contribution_label(program_idx)
                )
            })?;
            currents.push(value);
            vm.context.currents.push(value);
            if program.branch_ordinal.is_none()
                && let Some((pos, neg)) = Self::infer_current_terminal_pair(program)
            {
                vm.context.set_branch_current(pos, neg, value);
            }
        }
        #[cfg(feature = "native")]
        Self::run_post_assignment_pass(vm.context, &self.model, native)?;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        Self::run_post_assignment_pass(vm.context, &self.model, wasm)?;

        Ok(currents)
    }

    /// Evaluate through the browser's fused driver.
    ///
    /// One dispatch replaces the assignment call plus one JavaScript round
    /// trip per stamp. The driver publishes contributions into the context's
    /// own arrays, so the post-pass and the finiteness audit below read the
    /// same state the per-entry path would have produced.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn try_evaluate_wasm_kernel(
        &mut self,
        mode: crate::vm::VerilogAEvaluationMode,
        record_tasks: bool,
    ) -> Result<Vec<f64>, VmError> {
        self.begin_evaluation_with_tasks(mode, record_tasks);
        let stamp_count = self.model.stamp_programs.len();
        if self.fused_program_active.len() != stamp_count {
            return Err(VmError::WasmJit(format!(
                "browser fused-evaluation buffer does not match compiled model shape ({}/{stamp_count} active flags); no interpreter fallback",
                self.fused_program_active.len()
            )));
        }

        self.context.prepare_indexed_currents(stamp_count);
        if self.context.variables.len() < self.model.num_variables {
            self.context.variables.resize(self.model.num_variables, 0.0);
        }

        let wasm = std::sync::Arc::clone(&self.wasm_jit_model);
        let fused = wasm
            .run_fused_kernel(&mut self.context, &self.fused_program_active, None)
            .map_err(VmError::WasmJit)?;
        if !fused {
            return Err(VmError::WasmJit(
                "browser JIT module is missing its fused evaluation entry; no interpreter fallback"
                    .into(),
            ));
        }

        for program_idx in 0..stamp_count {
            if self.fused_program_active[program_idx] != 0 {
                Self::finite_stamp_value(
                    self.context.currents[program_idx],
                    &self.model,
                    program_idx,
                    None,
                    "contribution during device evaluation",
                )?;
            }
        }
        Self::run_post_assignment_pass(&mut self.context, &self.model, wasm.as_ref())?;

        Ok(self.context.currents.clone())
    }

    #[cfg(feature = "native")]
    fn try_evaluate_native_kernel(
        &mut self,
        mode: crate::vm::VerilogAEvaluationMode,
        record_tasks: bool,
    ) -> Result<Vec<f64>, VmError> {
        self.begin_evaluation_with_tasks(mode, record_tasks);
        let model = &self.model;
        let native = self.native_model.as_ref();
        let stamp_count = model.stamp_programs.len();
        if self.fused_program_active.len() != stamp_count {
            return Err(VmError::NativeJit(format!(
                "native fused-evaluation buffer does not match compiled model shape ({}/{stamp_count} active flags); no interpreter fallback",
                self.fused_program_active.len()
            )));
        }

        {
            let context = &mut self.context;
            context.prepare_indexed_currents(stamp_count);
            if context.variables.len() < model.num_variables {
                context.variables.resize(model.num_variables, 0.0);
            }
            Self::ensure_native_prelude_slots(context, native)?;
            Self::validate_native_storage(context, native)?;
            Self::validate_native_terminal_pair_table(context, native.num_terminals)?;
            Self::validate_native_branch_unknowns(
                context,
                native.evaluation_kernel_branch_unknowns(),
            )?;

            let ctx = crate::native::EvalContext::from_vm_context(context);
            let io = NativeStampKernelIo {
                program_active: self.fused_program_active.as_ptr(),
                jacobians: std::ptr::null_mut(),
            };
            let vars = context.variables.evaluation_ptr();
            ctx.clear_runtime_error();
            if !native.run_evaluation_kernel(&ctx, vars, &io) {
                return Err(VmError::NativeJit(
                    "native JIT image is missing its fused evaluation entry; no interpreter fallback"
                        .into(),
                ));
            }
            if let Some(error) = ctx.take_native_runtime_error() {
                return Err(Self::native_kernel_error_to_vm(model, error));
            }
        }

        for program_idx in 0..stamp_count {
            if self.fused_program_active[program_idx] != 0 {
                Self::finite_stamp_value(
                    self.context.currents[program_idx],
                    &self.model,
                    program_idx,
                    None,
                    "contribution during device evaluation",
                )?;
            }
        }
        Self::run_post_assignment_pass(&mut self.context, model, native)?;

        Ok(self.context.currents.clone())
    }

    /// Whether the latest evaluation neither limited a proposal nor requested
    /// another Newton iteration with `$discontinuity(-1)`.
    #[inline]
    pub fn limiter_converged(&self) -> bool {
        self.context.limiter_active == 0
            && matches!(self.discontinuity_flags(), None | Some(0.0 | 1.0))
    }

    /// Whether the module limits its own Newton iterates through a `$limit`
    /// call, as a SPICE junction device does with pnjlim. Every equation of a
    /// module that limits carries a limiter correction, and no equation of
    /// one that does not.
    #[inline]
    pub fn limits_newton_steps(&self) -> bool {
        self.model
            .stamp_programs
            .iter()
            .any(|stamp| stamp.limiter_correction.is_some())
    }

    #[inline]
    fn begin_evaluation(&mut self, mode: crate::vm::VerilogAEvaluationMode) {
        self.begin_evaluation_with_tasks(mode, true);
    }

    /// Begin a pass that observes the point the value pass already evaluated.
    ///
    /// A reactive stamp and a noise-source read are both taken at a solution
    /// some evaluation has already loaded, and neither is the pass whose
    /// result is accepted; the engine's order is a nonlinear value pass, the
    /// small-signal observations of that same point, and then the acceptance
    /// that commits it. So an observation must leave the candidate exactly as
    /// it found it, and cannot go through [`Self::begin_evaluation`]: an
    /// observation runs only the assignment pass and the entries it asked
    /// for, so nothing in it is obliged to republish an integration candidate
    /// that pass reopened. The bytecode lowering's reactive Jacobian is
    /// `dQ/dx` alone and republishes none, which is how a reactive stamp
    /// between the value pass and `advance_state` used to leave a `ddt` site's
    /// accepted history standing at the operating point for a whole run.
    ///
    /// The evaluation mode is still installed: the observation surfaces
    /// evaluate under small-signal rules, which is what keeps a named limiter
    /// out of their assignment pass.
    fn begin_observation(&mut self, mode: crate::vm::VerilogAEvaluationMode) {
        self.context.evaluation_mode = mode;
        self.context.begin_stateful_observation();
        self.context.prepare_procedural_replay();
    }

    fn begin_evaluation_with_tasks(
        &mut self,
        mode: crate::vm::VerilogAEvaluationMode,
        record_tasks: bool,
    ) {
        self.context.evaluation_mode = mode;
        if record_tasks
            && mode.dynamic_operators_enabled()
            && self.asks_nothing_of_a_step()
            && !self.context.records_tasks()
        {
            self.context.begin_plain_evaluation();
            return;
        }
        self.context
            .begin_stateful_evaluation_with_tasks(record_tasks);
    }

    /// Give the context room for every slot this model's prelude publishes,
    /// then refuse the dispatch if it still does not have it.
    ///
    /// Sizing here rather than beside `variables`: the requirement is a
    /// property of the *plan* the model was compiled through, and the
    /// interpreter that owns the context has never had to know one. The
    /// validation is not redundant with the resize — a caller that reached a
    /// native entry by another road would otherwise have generated code
    /// addressing the array by a compile-time index it cannot check.
    #[cfg(feature = "native")]
    #[inline]
    fn ensure_native_prelude_slots(
        context: &mut VmContext,
        native: &NativeModel,
    ) -> Result<(), VmError> {
        let required = native.required_storage().prelude_slots;
        if context.prelude_slots.len() < required {
            context.prelude_slots.resize(required, 0.0);
        }
        native
            .required_storage()
            .validate_prelude_slot_storage(context.prelude_slots.len())
            .map_err(|error| VmError::NativeJit(error.to_string()))
    }

    #[cfg(feature = "native")]
    fn native_entry_dependencies<'a>(
        native: &'a NativeModel,
        entry: NativeValueEntry,
    ) -> Result<NativeEntryDependencies<'a>, VmError> {
        Ok(match entry {
            NativeValueEntry::ParameterDefault(_) => NativeEntryDependencies {
                current_pairs: &[],
                prior_currents: &[],
                branch_unknowns: &[],
            },
            NativeValueEntry::StaticCondition(index) => NativeEntryDependencies {
                current_pairs: &[],
                prior_currents: &[],
                branch_unknowns: native
                    .static_condition_branch_unknowns(index)
                    .ok_or_else(|| Self::missing_native_static_condition_entry(index))?,
            },
            NativeValueEntry::StampValue(index) | NativeValueEntry::LimiterCorrection(index) => {
                NativeEntryDependencies {
                    current_pairs: native
                        .stamp_value_current_pairs(index)
                        .ok_or_else(|| Self::missing_native_stamp_value_entry(index))?,
                    prior_currents: native
                        .stamp_value_prior_currents(index)
                        .ok_or_else(|| Self::missing_native_stamp_value_entry(index))?,
                    branch_unknowns: native
                        .stamp_value_branch_unknowns(index)
                        .ok_or_else(|| Self::missing_native_stamp_value_entry(index))?,
                }
            }
            NativeValueEntry::Jacobian { stamp, entry } => NativeEntryDependencies {
                current_pairs: native
                    .jacobian_current_pairs(stamp, entry)
                    .ok_or_else(|| Self::missing_native_jacobian_entry(stamp, entry))?,
                prior_currents: native
                    .jacobian_prior_currents(stamp, entry)
                    .ok_or_else(|| Self::missing_native_jacobian_entry(stamp, entry))?,
                branch_unknowns: native
                    .jacobian_branch_unknowns(stamp, entry)
                    .ok_or_else(|| Self::missing_native_jacobian_entry(stamp, entry))?,
            },
            NativeValueEntry::ReactiveJacobian { stamp, entry } => NativeEntryDependencies {
                current_pairs: native
                    .reactive_jacobian_current_pairs(stamp, entry)
                    .ok_or_else(|| Self::missing_native_reactive_jacobian_entry(stamp, entry))?,
                prior_currents: native
                    .reactive_jacobian_prior_currents(stamp, entry)
                    .ok_or_else(|| Self::missing_native_reactive_jacobian_entry(stamp, entry))?,
                branch_unknowns: native
                    .reactive_jacobian_branch_unknowns(stamp, entry)
                    .ok_or_else(|| Self::missing_native_reactive_jacobian_entry(stamp, entry))?,
            },
            NativeValueEntry::NoisePsd(index) => NativeEntryDependencies {
                current_pairs: native
                    .noise_psd_current_pairs(index)
                    .ok_or_else(|| Self::missing_native_noise_psd_entry(index))?,
                prior_currents: native
                    .noise_psd_prior_currents(index)
                    .ok_or_else(|| Self::missing_native_noise_psd_entry(index))?,
                branch_unknowns: native
                    .noise_psd_branch_unknowns(index)
                    .ok_or_else(|| Self::missing_native_noise_psd_entry(index))?,
            },
            NativeValueEntry::NoiseExponent(index) => NativeEntryDependencies {
                current_pairs: native
                    .noise_exponent_current_pairs(index)
                    .ok_or_else(|| Self::missing_native_noise_exponent_entry(index))?,
                prior_currents: native
                    .noise_exponent_prior_currents(index)
                    .ok_or_else(|| Self::missing_native_noise_exponent_entry(index))?,
                branch_unknowns: native
                    .noise_exponent_branch_unknowns(index)
                    .ok_or_else(|| Self::missing_native_noise_exponent_entry(index))?,
            },
        })
    }

    /// Run one value-returning native entry point, or the program itself on
    /// the frame oracle's interpreted twin.
    #[cfg(feature = "native")]
    fn run_value_program(
        vm: &mut Vm<'_>,
        #[cfg_attr(not(feature = "frame-oracle"), allow(unused_variables))]
        program: &crate::codegen::BytecodeProgram,
        native: &NativeModel,
        entry: NativeValueEntry,
    ) -> Result<f64, VmError> {
        #[cfg(feature = "frame-oracle")]
        if Self::interprets_periodic_frame(vm.context) {
            return vm.execute(program);
        }
        Self::ensure_native_prelude_slots(vm.context, native)?;
        Self::validate_native_storage(vm.context, native)?;
        let dependencies = Self::native_entry_dependencies(native, entry)?;
        Self::validate_native_current_pairs(
            vm.context,
            native.num_terminals,
            dependencies.current_pairs,
        )?;
        Self::validate_native_prior_currents(vm.context, dependencies.prior_currents)?;
        Self::validate_native_branch_unknowns(vm.context, dependencies.branch_unknowns)?;

        let ctx = crate::native::EvalContext::from_vm_context(vm.context);
        let vars_ptr = vm.context.variables.as_ptr();
        ctx.clear_runtime_error();
        let value = match entry {
            NativeValueEntry::ParameterDefault(index) => native
                .run_parameter_default(index, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_parameter_default_entry(index))?,
            NativeValueEntry::StaticCondition(index) => native
                .run_static_condition(index, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_static_condition_entry(index))?,
            NativeValueEntry::StampValue(index) => native
                .run_stamp_value(index, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_stamp_value_entry(index))?,
            NativeValueEntry::LimiterCorrection(index) => native
                .run_limiter_correction(index, &ctx, vars_ptr)
                .ok_or_else(|| {
                    VmError::NativeJit(format!("missing native limiter correction {index}"))
                })?,
            NativeValueEntry::Jacobian { stamp, entry } => native
                .run_jacobian(stamp, entry, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_jacobian_entry(stamp, entry))?,
            NativeValueEntry::ReactiveJacobian { stamp, entry } => native
                .run_reactive_jacobian(stamp, entry, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_reactive_jacobian_entry(stamp, entry))?,
            NativeValueEntry::NoisePsd(index) => native
                .run_noise_psd(index, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_noise_psd_entry(index))?,
            NativeValueEntry::NoiseExponent(index) => native
                .run_noise_exponent(index, &ctx, vars_ptr)
                .ok_or_else(|| Self::missing_native_noise_exponent_entry(index))?,
        };
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        Ok(value)
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_current_pairs(
        context: &VmContext,
        compiled_terminal_count: usize,
        current_pairs: &[usize],
    ) -> Result<(), VmError> {
        if current_pairs.is_empty() {
            return Ok(());
        }

        let terminal_count = context.terminal_count();
        if terminal_count != compiled_terminal_count {
            return Err(Self::mismatched_native_terminal_context(
                compiled_terminal_count,
                terminal_count,
            ));
        }
        if compiled_terminal_count == 0 {
            return Err(Self::missing_native_terminal_pair_current_slot(0));
        }
        for pair_index in current_pairs {
            let Some((pos, neg)) =
                terminal_pair_current_endpoints(*pair_index, compiled_terminal_count)
            else {
                return Err(Self::missing_native_terminal_pair_current_slot(*pair_index));
            };
            context
                .try_current(pos, neg)
                .map_err(|_| Self::missing_native_terminal_pair_current_slot(*pair_index))?;
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_current_pair_storage(
        context: &VmContext,
        compiled_terminal_count: usize,
        current_pairs: &[usize],
    ) -> Result<(), VmError> {
        if current_pairs.is_empty() {
            return Ok(());
        }

        let terminal_count = context.terminal_count();
        if terminal_count != compiled_terminal_count {
            return Err(Self::mismatched_native_terminal_context(
                compiled_terminal_count,
                terminal_count,
            ));
        }
        let available = context.terminal_pair_currents_len();
        for pair_index in current_pairs {
            if terminal_pair_current_endpoints(*pair_index, compiled_terminal_count).is_none()
                || *pair_index >= available
            {
                return Err(Self::missing_native_terminal_pair_current_slot(*pair_index));
            }
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_terminal_pair_table(
        context: &VmContext,
        compiled_terminal_count: usize,
    ) -> Result<(), VmError> {
        let terminal_count = context.terminal_count();
        if terminal_count != compiled_terminal_count {
            return Err(Self::mismatched_native_terminal_context(
                compiled_terminal_count,
                terminal_count,
            ));
        }
        let expected = terminal_pair_current_len(compiled_terminal_count).ok_or_else(|| {
            VmError::NativeJit(
                "native terminal-pair current table dimensions overflow; no interpreter fallback"
                    .into(),
            )
        })?;
        let available = context.terminal_pair_currents_len();
        if available != expected {
            return Err(Self::missing_native_terminal_pair_current_slot(
                available.min(expected.saturating_sub(1)),
            ));
        }
        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_storage(context: &VmContext, native: &NativeModel) -> Result<(), VmError> {
        Self::validate_native_voltage_storage(
            context,
            native.num_terminals,
            native.num_internal_nodes,
        )?;
        Self::validate_native_parameter_storage(context, native.num_parameters)?;
        Self::validate_native_variable_storage(context, native.num_variables)?;
        // Pure algebraic kernels never address the integration, table or
        // event arrays. The prelude is still checked against this instance.
        if native.only_requires_prelude_storage() {
            return Self::validate_native_runtime_storage_len(
                "prelude slot storage",
                native.required_storage().prelude_slots,
                context.prelude_slots.len(),
            );
        }
        Self::validate_native_runtime_storage(context, native.required_storage())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_voltage_storage(
        context: &VmContext,
        required_terminals: usize,
        required_internal_nodes: usize,
    ) -> Result<(), VmError> {
        if context.voltages.len() < required_terminals {
            return Err(Self::missing_native_voltage_storage(
                required_terminals,
                context.voltages.len(),
            ));
        }
        if context.voltages.len() != required_terminals {
            return Err(Self::mismatched_native_terminal_context(
                required_terminals,
                context.voltages.len(),
            ));
        }
        if context.internal_voltages.len() < required_internal_nodes {
            return Err(Self::missing_native_internal_voltage_storage(
                required_internal_nodes,
                context.internal_voltages.len(),
            ));
        }
        if context.port_connected.len() < required_terminals {
            return Err(Self::missing_native_port_connected_storage(
                required_terminals,
                context.port_connected.len(),
            ));
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_parameter_storage(
        context: &VmContext,
        required: usize,
    ) -> Result<(), VmError> {
        if context.parameters.len() < required {
            return Err(Self::missing_native_parameter_storage(
                required,
                context.parameters.len(),
            ));
        }
        if context.param_given.len() < required {
            return Err(Self::missing_native_param_given_storage(
                required,
                context.param_given.len(),
            ));
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_variable_storage(
        context: &VmContext,
        required: usize,
    ) -> Result<(), VmError> {
        if context.variables.len() < required {
            return Err(Self::missing_native_variable_storage(
                required,
                context.variables.len(),
            ));
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_runtime_storage(
        context: &VmContext,
        required: NativeRequiredStorage,
    ) -> Result<(), VmError> {
        // The prelude slot array, first: generated code addresses it by a
        // compile-time index, so a short array is an out-of-bounds write rather
        // than a wrong answer.
        Self::validate_native_runtime_storage_len(
            "prelude slot storage",
            required.prelude_slots,
            context.prelude_slots.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "state-value storage",
            required.state_values,
            context.state_values.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "prior state-value storage",
            required.state_values_prev,
            context.state_values_prev.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "older state-value storage",
            required.state_values,
            context.state_values_older.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "candidate state-derivative storage",
            required.state_values,
            context.state_derivatives.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "prior state-derivative storage",
            required.state_values,
            context.state_derivatives_prev.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "state-initialization flag storage",
            required.state_initialized,
            context.state_initialized.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "integration candidate-valid storage",
            required.state_candidate_valid,
            context.state_candidate_valid.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "integration older-candidate storage",
            required.state_older_candidate,
            context.state_older_candidate.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "lookup-table storage",
            required.lookup_tables,
            context.lookup_tables.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "Laplace filter storage",
            required.laplace_filters,
            context.laplace_filters.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "zi filter storage",
            required.zi_filters,
            context.zi_filters.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "transition filter storage",
            required.transition_filters,
            context.transition_filters.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "slew filter storage",
            required.slew_filters,
            context.slew_filters.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "delay-buffer storage",
            required.delay_buffers,
            context.delay_buffers.len(),
        )?;
        Self::validate_native_runtime_storage_len(
            "cross-detector storage",
            required.cross_detectors,
            context.cross_detectors.len(),
        )
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_runtime_storage_len(
        label: &str,
        required: usize,
        available: usize,
    ) -> Result<(), VmError> {
        if available < required {
            return Err(Self::missing_native_runtime_storage(
                label, required, available,
            ));
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_prior_currents(
        context: &VmContext,
        prior_currents: &[usize],
    ) -> Result<(), VmError> {
        for current_index in prior_currents {
            if *current_index >= context.currents.len() {
                return Err(VmError::NativeJit(format!(
                    "native stamp requires prior contribution current {current_index}, but only {} current(s) have been evaluated; no interpreter fallback",
                    context.currents.len()
                )));
            }
        }

        Ok(())
    }

    #[cfg(feature = "native")]
    #[inline]
    fn validate_native_branch_unknowns(
        context: &VmContext,
        branch_unknowns: &[usize],
    ) -> Result<(), VmError> {
        for index in branch_unknowns {
            if *index >= context.branch_current_values.len() {
                return Err(Self::missing_native_branch_current_unknown(
                    *index,
                    context.branch_current_values.len(),
                ));
            }
        }

        Ok(())
    }

    /// Dispatch one value entry through the required worker-installed module.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_value_program(
        vm: &mut Vm<'_>,
        _program: &crate::codegen::BytecodeProgram,
        wasm: &WasmJitExecutable,
        entry: WasmJitExecutableEntry,
    ) -> Result<f64, VmError> {
        wasm.run_entry(entry, vm.context).map_err(VmError::WasmJit)
    }

    /// Run one value-returning bytecode program.
    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn run_value_program(
        vm: &mut Vm<'_>,
        program: &crate::codegen::BytecodeProgram,
    ) -> Result<f64, VmError> {
        vm.execute(program)
    }

    /// Execute the assignment pass through the required native entry point.
    #[cfg(feature = "native")]
    fn run_assignment_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        native: &NativeModel,
    ) -> Result<(), VmError> {
        #[cfg(feature = "frame-oracle")]
        if Self::interprets_periodic_frame(vm.context) {
            return Self::run_interpreted_assignment_pass(vm, model);
        }
        Self::run_variable_assignment_pass(vm, model, native)?;
        // The CFG prelude writes the residual/Jacobian slots once per
        // numerical evaluation. Static topology queries never read them.
        Self::validate_native_branch_unknowns(vm.context, native.prelude_branch_unknowns())?;
        let ctx = crate::native::EvalContext::from_vm_context(vm.context);
        let vars_ptr = vm.context.variables.evaluation_ptr();
        ctx.clear_runtime_error();
        native.run_prelude(&ctx, vars_ptr);
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        Ok(())
    }

    /// Refresh variable slots without evaluating the CFG's dynamic equations.
    #[cfg(feature = "native")]
    fn run_variable_assignment_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        native: &NativeModel,
    ) -> Result<(), VmError> {
        if vm.context.variables.len() < model.num_variables {
            vm.context.variables.resize(model.num_variables, 0.0);
        }
        Self::ensure_native_prelude_slots(vm.context, native)?;
        Self::validate_native_storage(vm.context, native)?;
        // Assignment loads can be guarded by runtime control flow. Validate
        // their memory contract here without rejecting a currently-unpublished
        // value that the generated code may never read.
        Self::validate_native_current_pair_storage(
            vm.context,
            native.num_terminals,
            native.assignment_current_pairs(),
        )?;
        Self::validate_native_prior_currents(vm.context, native.assignment_prior_currents())?;
        Self::validate_native_branch_unknowns(vm.context, native.assignment_branch_unknowns())?;
        let ctx = crate::native::EvalContext::from_vm_context(vm.context);
        let vars_ptr = vm.context.variables.evaluation_ptr();
        ctx.clear_runtime_error();
        native.run_assignments(&ctx, vars_ptr);
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        Ok(())
    }

    /// Execute the observation pass through its own image.
    ///
    /// The same two phases in the same order as an evaluation ran them, and
    /// validated the same way: the pre-current phase against storage that may
    /// hold an unpublished contribution, the post-current phase against the
    /// completed vector the evaluation published. There is no prelude here —
    /// this image has no entries for one to publish slots for.
    #[cfg(feature = "native")]
    fn run_observation_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        observation: &NativeModel,
    ) -> Result<(), VmError> {
        if vm.context.variables.len() < model.num_variables {
            vm.context.variables.resize(model.num_variables, 0.0);
        }
        Self::validate_native_storage(vm.context, observation)?;
        Self::validate_native_current_pair_storage(
            vm.context,
            observation.num_terminals,
            observation.assignment_current_pairs(),
        )?;
        Self::validate_native_prior_currents(vm.context, observation.assignment_prior_currents())?;
        Self::validate_native_branch_unknowns(
            vm.context,
            observation.assignment_branch_unknowns(),
        )?;
        let has_post_pass = observation.has_post_assignment_pass();
        if has_post_pass {
            Self::validate_native_current_pairs(
                vm.context,
                observation.num_terminals,
                observation.post_assignment_current_pairs(),
            )?;
            Self::validate_native_prior_currents(
                vm.context,
                observation.post_assignment_prior_currents(),
            )?;
            Self::validate_native_branch_unknowns(
                vm.context,
                observation.post_assignment_branch_unknowns(),
            )?;
        }
        let ctx = crate::native::EvalContext::from_vm_context(vm.context);
        let vars_ptr = vm.context.variables.as_mut_ptr();
        ctx.clear_runtime_error();
        observation.run_assignments(&ctx, vars_ptr);
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        if has_post_pass {
            observation.run_post_assignments(&ctx, vars_ptr);
            if let Some(error) = ctx.take_native_runtime_error() {
                return Err(Self::native_runtime_error_to_vm(error));
            }
        }
        Ok(())
    }

    /// Execute assignments that consume the completed contribution-current
    /// vector. These entries are never run while contribution slots are still
    /// being populated.
    #[cfg(feature = "native")]
    #[inline]
    fn run_post_assignment_pass(
        context: &mut VmContext,
        model: &CompiledModel,
        native: &NativeModel,
    ) -> Result<(), VmError> {
        // The interpreter's assignment pass has no separate post-current half.
        #[cfg(feature = "frame-oracle")]
        if Self::interprets_periodic_frame(context) {
            return Ok(());
        }
        if !native.has_post_assignment_pass() {
            return Ok(());
        }
        if context.variables.len() < model.num_variables {
            context.variables.resize(model.num_variables, 0.0);
        }
        Self::ensure_native_prelude_slots(context, native)?;
        Self::validate_native_storage(context, native)?;
        Self::validate_native_current_pairs(
            context,
            native.num_terminals,
            native.post_assignment_current_pairs(),
        )?;
        Self::validate_native_prior_currents(context, native.post_assignment_prior_currents())?;
        Self::validate_native_branch_unknowns(context, native.post_assignment_branch_unknowns())?;
        let ctx = crate::native::EvalContext::from_vm_context(context);
        let vars_ptr = context.variables.evaluation_ptr();
        ctx.clear_runtime_error();
        if !native.run_post_assignments(&ctx, vars_ptr) {
            return Err(VmError::NativeJit(
                "native JIT image is missing its post-current assignment entry; no interpreter fallback"
                    .into(),
            ));
        }
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        Ok(())
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_assignment_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        wasm: &WasmJitExecutable,
    ) -> Result<(), VmError> {
        Self::run_variable_assignment_pass(vm, model, wasm)?;
        wasm.run_prelude(vm.context).map_err(VmError::WasmJit)
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_variable_assignment_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        wasm: &WasmJitExecutable,
    ) -> Result<(), VmError> {
        if vm.context.variables.len() < model.num_variables {
            vm.context.variables.resize(model.num_variables, 0.0);
        }
        wasm.run_assignments(vm.context).map_err(VmError::WasmJit)
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_post_assignment_pass(
        context: &mut VmContext,
        model: &CompiledModel,
        wasm: &WasmJitExecutable,
    ) -> Result<(), VmError> {
        if context.variables.len() < model.num_variables {
            context.variables.resize(model.num_variables, 0.0);
        }
        wasm.run_post_assignments(context).map_err(VmError::WasmJit)
    }

    /// Execute the assignment pass through the bytecode interpreter.
    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn run_assignment_pass(vm: &mut Vm<'_>, model: &CompiledModel) -> Result<(), VmError> {
        Self::run_interpreted_assignment_pass(vm, model)
    }

    /// The assignment pass on the bytecode interpreter: the interpreter
    /// route's evaluation, and the frame oracle's interpreted twin's.
    #[cfg(any(
        feature = "frame-oracle",
        not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))
    ))]
    fn run_interpreted_assignment_pass(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
    ) -> Result<(), VmError> {
        if vm.context.variables.len() < model.num_variables {
            vm.context.variables.resize(model.num_variables, 0.0);
        }
        Self::execute_assignment_steps(vm, &model.variable_names, &model.assignment_steps)
    }

    #[cfg(feature = "native")]
    fn populate_noise_current_probe_cache(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        program_active: &[bool],
        native: &NativeModel,
    ) -> Result<(), VmError> {
        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            let active = program_active.get(program_idx).copied().unwrap_or(true);
            let value = if active {
                let value = Self::run_value_program(
                    vm,
                    &program.value_program,
                    native,
                    NativeValueEntry::StampValue(program_idx),
                )?;
                Self::finite_result(value, || {
                    format!(
                        "{} during noise evaluation",
                        model.contribution_label(program_idx)
                    )
                })?
            } else {
                0.0
            };
            Self::cache_current_probe_value(vm.context, program, value, active);
        }
        Ok(())
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn populate_noise_current_probe_cache(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        program_active: &[bool],
        wasm: &WasmJitExecutable,
    ) -> Result<(), VmError> {
        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            let active = program_active.get(program_idx).copied().unwrap_or(true);
            let value = if active {
                let value = Self::run_value_program(
                    vm,
                    &program.value_program,
                    wasm,
                    WasmJitExecutableEntry::StampValue(program_idx),
                )?;
                Self::finite_result(value, || {
                    format!(
                        "{} during noise evaluation",
                        model.contribution_label(program_idx)
                    )
                })?
            } else {
                0.0
            };
            Self::cache_current_probe_value(vm.context, program, value, active);
        }
        Ok(())
    }

    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn populate_noise_current_probe_cache(
        vm: &mut Vm<'_>,
        model: &CompiledModel,
        program_active: &[bool],
    ) -> Result<(), VmError> {
        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            let active = program_active.get(program_idx).copied().unwrap_or(true);
            let value = if active {
                let value = vm.execute(&program.value_program)?;
                Self::finite_result(value, || {
                    format!(
                        "{} during noise evaluation",
                        model.contribution_label(program_idx)
                    )
                })?
            } else {
                0.0
            };
            Self::cache_current_probe_value(vm.context, program, value, active);
        }
        Ok(())
    }

    fn cache_current_probe_value(
        context: &mut VmContext,
        program: &crate::codegen::StampProgram,
        value: f64,
        active: bool,
    ) {
        context.currents.push(value);
        if active
            && program.branch_ordinal.is_none()
            && let Some((pos, neg)) = Self::infer_current_terminal_pair(program)
        {
            context.set_branch_current(pos, neg, value);
        }
    }

    /// Execute a sequence of evaluation steps (assignments and runtime
    /// loops), recursively.
    ///
    /// Only the interpreter route and the frame oracle's interpreted twin run
    /// it: a build that compiles models has nothing else to run it for.
    #[cfg(any(
        feature = "frame-oracle",
        not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))
    ))]
    fn execute_assignment_steps(
        vm: &mut Vm<'_>,
        names: &[SmolStr],
        steps: &[crate::codegen::AssignmentStep],
    ) -> Result<(), VmError> {
        let column = |slot: usize| {
            names
                .get(slot)
                .map(|name| crate::vm::assignment_column(name))
                .unwrap_or_default()
        };
        for step in steps {
            match step {
                crate::codegen::AssignmentStep::Initialization { .. } => {}
                crate::codegen::AssignmentStep::Task(task) => vm.execute_analog_task(task)?,
                crate::codegen::AssignmentStep::Assign(assignment) => {
                    if assignment.var_index >= vm.context.variables.len() {
                        return Err(VmError::InvalidInstruction(
                            "assignment target variable is outside runtime storage",
                        ));
                    }
                    vm.context.derivative_column = column(assignment.var_index);
                    let value = vm.execute(&assignment.program)?;
                    vm.context.record_analog_occurrence(
                        assignment.var_index,
                        value,
                        assignment.occurrence_source,
                    )?;
                    vm.context.variables[assignment.var_index] = value;
                }
                crate::codegen::AssignmentStep::AssignIndexed {
                    base,
                    len,
                    lower,
                    index,
                    value,
                    occurrence_source,
                } => {
                    vm.context.derivative_column = crate::vm::DerivativeColumn::Value;
                    let slot = vm
                        .execute(index)
                        .and_then(|raw| Vm::array_slot(raw, *base, *len, *lower));
                    let slot = slot?;
                    if slot >= vm.context.variables.len() {
                        return Err(VmError::InvalidInstruction(
                            "indexed assignment target is outside runtime storage",
                        ));
                    }
                    vm.context.derivative_column = column(slot);
                    let value = vm.execute(value)?;
                    vm.context
                        .record_analog_occurrence(slot, value, *occurrence_source)?;
                    vm.context.variables[slot] = value;
                }
                crate::codegen::AssignmentStep::Loop { condition, body } => {
                    // A loop runs as long as its condition holds. One that
                    // never clears is ended by the run's abort hook, polled
                    // every `POLL_INTERVAL` trips.
                    let mut until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
                    loop {
                        vm.context.derivative_column = crate::vm::DerivativeColumn::Value;
                        let active = vm.execute(condition)?;
                        if active == 0.0 {
                            break;
                        }
                        Self::execute_assignment_steps(vm, names, body)?;
                        until_poll -= 1;
                        if until_poll == 0 {
                            if rspice_veriloga_runtime::loop_abort::aborted() {
                                return Err(VmError::Aborted);
                            }
                            until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Compute Jacobian entries, surfacing runtime model errors as
    /// diagnostics instead of panicking.
    ///
    /// Returns (value, row_terminal, col_terminal, is_current) for each derivative.
    pub fn try_compute_jacobian(&mut self) -> Result<Vec<JacobianEntry>, VmError> {
        self.try_initialize_analysis()?;
        let replay = !self.context.numerical_evaluation_valid;
        let mut observation = self.context.clone();
        observation.record_task_effects = false;
        // A standalone Jacobian query belongs to the current nonlinear
        // evaluation and must not erase the convergence result established by
        // its value pass or advance limiter history a second time. Reuse its
        // pinned previous-Newton history and mode: nonlinear derivatives need
        // the same limited primal values that the value pass evaluated.
        let context = &mut observation;
        if replay {
            context.begin_stateful_evaluation_with_tasks(false);
        }
        let model = &self.model;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();

        context.clear_currents();
        context.currents.reserve(model.stamp_programs.len());

        let program_active = &self.program_active;
        let mut vm = Vm::new(context);
        if replay {
            Self::run_assignment_pass(
                &mut vm,
                model,
                #[cfg(feature = "native")]
                native,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm,
            )?;
        }
        let mut entries = Vec::new();

        for (prog_idx, program) in model.stamp_programs.iter().enumerate() {
            if !program_active.get(prog_idx).copied().unwrap_or(true) {
                vm.context.currents.push(0.0);
                continue;
            }
            let value = Self::run_value_program(
                &mut vm,
                &program.value_program,
                #[cfg(feature = "native")]
                native,
                #[cfg(feature = "native")]
                NativeValueEntry::StampValue(prog_idx),
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                WasmJitExecutableEntry::StampValue(prog_idx),
            )?;
            let value = Self::finite_result(value, || {
                format!(
                    "{} during Jacobian evaluation",
                    model.contribution_label(prog_idx)
                )
            })?;
            vm.context.currents.push(value);
            if program.branch_ordinal.is_none()
                && let Some((pos, neg)) = Self::infer_current_terminal_pair(program)
            {
                vm.context.set_branch_current(pos, neg, value);
            }

            for (jac_idx, jac_entry) in program.jacobian_programs.iter().enumerate() {
                let value = Self::run_value_program(
                    &mut vm,
                    &jac_entry.program,
                    #[cfg(feature = "native")]
                    native,
                    #[cfg(feature = "native")]
                    NativeValueEntry::Jacobian {
                        stamp: prog_idx,
                        entry: jac_idx,
                    },
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    wasm,
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    WasmJitExecutableEntry::Jacobian {
                        stamp: prog_idx,
                        entry: jac_idx,
                    },
                )?;
                let value =
                    Self::finite_result(value, || format!("Jacobian {prog_idx}:{jac_idx}"))?;
                entries.push(JacobianEntry {
                    value: jac_entry.sign * value,
                    row: jac_entry.row.clone(),
                    col: jac_entry.col.clone(),
                    program_idx: prog_idx,
                    jacobian_idx: jac_idx,
                });
            }
        }
        #[cfg(feature = "native")]
        Self::run_post_assignment_pass(vm.context, model, native)?;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        Self::run_post_assignment_pass(vm.context, model, wasm)?;

        Ok(entries)
    }

    /// Stamp device into matrix and RHS
    ///
    /// This is the main interface for circuit simulation.
    ///
    /// # Arguments
    /// * `matrix_add` - Callback to add value at (row, col) in circuit matrix
    /// * `rhs_add` - Callback to add value at (node) in RHS vector
    /// * `circuit_voltages` - Current voltage solution
    pub fn stamp<M, R>(&mut self, circuit_voltages: &[f64], mut matrix_add: M, mut rhs_add: R)
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        if let Err(err) = self.try_stamp(circuit_voltages, &mut matrix_add, &mut rhs_add) {
            panic!(
                "Verilog-A device '{}' model '{}' stamping failed: {}",
                self.name, self.model.name, err
            );
        }
    }

    /// Checked stamping path for callers that can turn Verilog-A runtime
    /// faults into simulator diagnostics.
    pub fn try_stamp<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let mode =
            crate::vm::VerilogAEvaluationMode::default_for_analysis(self.context.analysis_type);
        self.try_stamp_with_mode(circuit_voltages, matrix_add, rhs_add, mode)
    }

    /// The entries no program computes: each branch unknown's incidence, and a
    /// unit diagonal on a current that no node's balance can see.
    ///
    /// That is the current of an undriven source branch; of a direct source
    /// whose two ends the instance binds to one circuit node, as a card that
    /// wires a thermal terminal to node 0 binds a module's own `Temp(t) <+ 0`;
    /// and of a shorting switch in its potential arm on one node the same way.
    /// Its column is empty, and the generated route allocates no unknown for
    /// it, as Xyce and OSDI collapse such a branch. Holding it on the diagonal
    /// keeps the matrix regular and leaves every other unknown as the
    /// collapsed circuit has it. An indirect source keeps its incidence: its
    /// row is a constraint that a branch on one node cannot meet.
    #[allow(clippy::too_many_arguments)]
    fn buffer_structural_branches(
        model: &CompiledModel,
        branch_active: &[bool],
        node_mapping: &[usize],
        internal_node_indices: &[usize],
        branch_current_indices: &[usize],
        self_shorted_switches: &[(usize, usize)],
        variables: &[f64],
        matrix_buffer: &mut Vec<(usize, usize, f64)>,
        multiplicity: f64,
    ) {
        for &(row, kind) in self_shorted_switches {
            if variables.get(kind) == Some(&1.0) {
                matrix_buffer.push((row, row, 1.0));
            }
        }
        for (ordinal, source) in model.branch_sources.iter().enumerate() {
            let br = Self::index_to_node(
                &StampIndex::Branch(ordinal),
                node_mapping,
                internal_node_indices,
                branch_current_indices,
            );
            let Some(br) = br else { continue };

            if !branch_active.get(ordinal).copied().unwrap_or(false) {
                matrix_buffer.push((br, br, 1.0));
                continue;
            }

            let pos = Self::index_to_node(
                &source.pos,
                node_mapping,
                internal_node_indices,
                branch_current_indices,
            );
            let neg = Self::index_to_node(
                &source.neg,
                node_mapping,
                internal_node_indices,
                branch_current_indices,
            );
            if pos == neg && !source.indirect {
                matrix_buffer.push((br, br, 1.0));
                continue;
            }

            if let Some(p) = pos {
                matrix_buffer.push((p, br, multiplicity));
                if !source.indirect {
                    matrix_buffer.push((br, p, 1.0));
                }
            }
            if let Some(n) = neg {
                matrix_buffer.push((n, br, -multiplicity));
                if !source.indirect {
                    matrix_buffer.push((br, n, -1.0));
                }
            }
        }
    }

    /// Checked stamping with an explicit evaluation policy. Static DAE probes
    /// run on an isolated copy, preserving accepted and candidate model state
    /// on both success and failure. Compiled code remains shared.
    pub fn try_stamp_with_mode<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        self.try_stamp_observing_currents(circuit_voltages, matrix_add, rhs_add, mode, None)
    }

    /// Inspect per-contribution physical currents before a static probe
    /// discards its private evaluation context.
    pub fn try_stamp_observing_currents<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
        mode: crate::vm::VerilogAEvaluationMode,
        observer: Option<&mut dyn FnMut(usize, f64)>,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let mut probe;
        let device = if mode.dynamic_operators_enabled() {
            self
        } else {
            probe = self.clone();
            &mut probe
        };
        device.try_stamp_candidate_with_mode(circuit_voltages, matrix_add, rhs_add, mode)?;
        if let Some(visit) = observer {
            device.visit_stamped_flows(visit);
        }
        Ok(())
    }

    /// Visit each physical flow before cancellation. The callback receives
    /// a circuit node ID and the magnitude including instance multiplicity.
    pub fn visit_stamped_flows(&self, mut visit: impl FnMut(usize, f64)) {
        let m = self.context.multiplicity.abs();
        let physical = |index: &StampIndex| match index {
            StampIndex::Terminal(_) => true,
            StampIndex::Internal(i) => self.model.internal_state_nodes.binary_search(i).is_err(),
            _ => false,
        };
        for (program, (&value, sources)) in self
            .model
            .stamp_programs
            .iter()
            .zip(self.context.currents.iter().zip(&self.matrix_indices.rhs))
        {
            if program.branch_ordinal.is_none() {
                if matches!(sources.as_slice(), [p,n] if p.node == n.node) {
                    continue;
                }
                for (source, location) in sources.iter().zip(&program.stamp_locations) {
                    if let Some(row) = source.node
                        && physical(&location.row)
                    {
                        visit(row + 1, value.abs() * m);
                    }
                }
            }
        }
        for (ordinal, (source, &current)) in self
            .model
            .branch_sources
            .iter()
            .zip(&self.context.branch_current_values)
            .enumerate()
        {
            if !self.branch_active.get(ordinal).copied().unwrap_or(false)
                || self
                    .branch_current_indices
                    .get(ordinal)
                    .copied()
                    .unwrap_or(0)
                    == 0
            {
                continue;
            }
            let endpoint = |end: &StampIndex| {
                physical(end)
                    .then(|| {
                        Self::index_to_node(
                            end,
                            &self.node_mapping,
                            &self.internal_node_indices,
                            &self.branch_current_indices,
                        )
                    })
                    .flatten()
            };
            let p = endpoint(&source.pos);
            let n = endpoint(&source.neg);
            if p == n {
                continue;
            }
            for row in [p, n].into_iter().flatten() {
                visit(row + 1, current.abs() * m);
            }
        }
    }

    fn try_stamp_candidate_with_mode<M, R>(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: M,
        rhs_add: R,
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64),
        R: FnMut(usize, f64),
    {
        let result = StampScratch::with(|scratch| {
            self.try_initialize_analysis()?;
            self.begin_charge_load(mode);
            if self.digital_event_rounds.is_some()
                && !self.takes_time_step()
                && mode.dynamic_operators_enabled()
            {
                let matrix = scratch.matrix.len();
                let sources = scratch.sources.len();
                self.evaluate_initial_rounds(|pass| {
                    scratch.matrix.truncate(matrix);
                    scratch.sources.truncate(sources);
                    pass.try_stamp_dispatch(scratch, circuit_voltages, mode)
                })?;
                self.finish_charge_load();
                scratch.publish(matrix_add, rhs_add);
                return Ok(());
            }
            self.try_stamp_dispatch(scratch, circuit_voltages, mode)?;
            self.finish_charge_load();
            self.run_deferred_event_pass(|pass| {
                // The event image must pass exactly the same checks. Append
                // its entries in the same scratch, retaining only the solved
                // left limit for publication.
                let matrix = scratch.matrix.len();
                let sources = scratch.sources.len();
                pass.try_stamp_dispatch(scratch, circuit_voltages, mode)?;
                scratch.matrix.truncate(matrix);
                scratch.sources.truncate(sources);
                Ok(())
            })?;
            scratch.publish(matrix_add, rhs_add);
            Ok(())
        });
        self.context.numerical_evaluation_valid = result.is_ok();
        if result.is_err() {
            self.context.charge_ledger.discard_load();
            self.context.discard_trial_candidate();
            self.context.invalidate_task_candidate();
        }
        result
    }

    /// Whether the instance is set to solve a time step, not a static point.
    #[inline]
    pub fn takes_time_step(&self) -> bool {
        self.context.analysis_type == 2 && self.context.timestep() > 0.0
    }

    /// Whether a second evaluation at the point of the last one, with nothing
    /// set in between, finds what that one found and leaves the instance as
    /// it is, in any mode that evaluates the dynamic operators.
    ///
    /// An evaluation starts from the accepted state and replaces the last
    /// one's candidate, so it does, unless the module has a named limiter,
    /// which starts from what the last evaluation left and which only some
    /// modes apply, or performs a task, whose record is kept per evaluation.
    pub fn evaluation_repeats(&self) -> bool {
        self.facts.named_limiter_slots(&self.model).is_empty()
            && !self.limits_newton_steps()
            && self.context.event_newton_retry.is_none()
            && !self.context.records_tasks()
            && self.context.periodic_frame.is_none()
            && self.context.small_signal_tape.is_none()
    }

    /// Whether no step has to be asked of this instance: its module has no
    /// event, limiter, filter, delay, task, `$bound_step` or
    /// `$discontinuity`, and an evaluation is a function of the unknowns, of
    /// what the host sets and of the accepted `ddt` and `idt` lanes alone.
    #[inline]
    pub fn asks_nothing_of_a_step(&self) -> bool {
        self.facts.plain_evaluation(&self.model)
    }

    /// Whether accepting a step moves anything on in this instance.
    pub fn keeps_accepted_state(&self) -> bool {
        !self.asks_nothing_of_a_step() || !self.context.state_values.is_empty()
    }

    /// Whether a time step tried from here and given up leaves nothing on the
    /// instance the next one can see, so that no image of the instance has to
    /// be kept while it is tried.
    ///
    /// Every evaluation of such a module starts from the accepted `ddt` and
    /// `idt` lanes, which only acceptance writes, and replaces the last one's
    /// candidate; the time, the step and its rule are set anew before the
    /// next attempt. The first step is no such attempt: it takes the operating
    /// point, which is still a candidate, into the accepted lanes.
    pub fn attempt_leaves_nothing(&self) -> bool {
        let context = &self.context;
        self.asks_nothing_of_a_step()
            && context.analysis_type == 2
            && context.integration_coefficients().active
            && !context.records_tasks()
            && context.periodic_frame.is_none()
            && context.small_signal_tape.is_none()
    }

    /// Whether what only acceptance writes is as `image` holds it.
    #[cfg(debug_assertions)]
    pub fn accepted_state_is_that_of(&self, image: &Self) -> bool {
        self.context.accepted_state_is_that_of(&image.context)
            && self.dynamic_charge_third_back == image.dynamic_charge_third_back
            && self.dynamic_charge_rotation_scratch == image.dynamic_charge_rotation_scratch
            && self.ddt_intervals == image.ddt_intervals
            && self.integration_controls == image.integration_controls
            && self.prev_discontinuity == image.prev_discontinuity
    }

    /// Whether evaluating a copy at `circuit_voltages` leaves it as this
    /// instance is: what [`Self::evaluation_repeats`] says of its last
    /// evaluation there.
    #[cfg(debug_assertions)]
    pub fn evaluation_stands(&self, circuit_voltages: &[f64]) -> bool {
        let mut copy = self.clone();
        copy.try_stamp(circuit_voltages, |_, _, _| {}, |_, _| {})
            .is_ok()
            && copy.context.holds_the_candidate_of(&self.context)
    }

    /// Record what the evaluation about to run finds of each `ddt`, where a
    /// transient step integrates one.
    fn begin_charge_load(&mut self, mode: crate::vm::VerilogAEvaluationMode) {
        let context = &mut self.context;
        let integrates = mode.dynamic_operators_enabled()
            && context.analysis_type == 2
            && context.integration_coefficients().active
            && context.periodic_frame.is_none()
            && context.small_signal_tape.is_none()
            && !self.dynamic_charge_slots.is_empty();
        context.charge_ledger.begin(
            integrates,
            self.dynamic_charge_slots.len(),
            context.state_values.len(),
            context.voltages.len() + context.internal_voltages.len(),
            context.branch_current_values.len(),
        );
    }

    /// End the record at the evaluation's own point, before its deferred
    /// events run.
    fn finish_charge_load(&mut self) {
        let context = &mut self.context;
        let charges = self.dynamic_charge_slots.iter().map(|&slot| {
            if context.state_candidate_valid[slot] == crate::vm::INTEGRATION_CANDIDATE_VALID {
                context.state_values[slot]
            } else {
                f64::NAN
            }
        });
        let unknowns = context
            .voltages
            .iter()
            .chain(&context.internal_voltages)
            .chain(&context.branch_current_values)
            .copied();
        context.charge_ledger.finish(charges, unknowns);
    }

    /// The linear system about to be solved holds this instance as its last
    /// evaluation stamped it.
    pub fn hold_solved_charges(&mut self) {
        self.context.charge_ledger.hold_solved_load();
    }

    /// A step begins: no balance of it has been solved.
    pub fn forget_solved_charges(&mut self) {
        self.context.charge_ledger.forget_solved_load();
    }

    /// Keep, for the next step's history, the charges the solved balance held
    /// in place of those the last evaluation, made at the solution, found.
    ///
    /// The balance held each charge linearized where it was loaded; the
    /// difference from the charge evaluated at the solution is of second
    /// order in the last Newton step, and kept, it would add up over the
    /// steps to charge no current brought. See
    /// [`rspice_veriloga_runtime::ChargeBalance`].
    pub fn settle_solved_charges(&mut self) {
        let context = &mut self.context;
        let circuit = context.integration_coefficients();
        let gear = &context.gear_derivatives;
        let (values, derivatives) = (&mut context.state_values, &mut context.state_derivatives);
        let (initialized, valid) = (&context.state_initialized, &context.state_candidate_valid);
        context
            .charge_ledger
            .settle(&self.dynamic_charge_slots, |slot, excess| {
                // A site without a history carried no current yet: whatever
                // charge it has is where it starts.
                if initialized[slot] && valid[slot] == crate::vm::INTEGRATION_CANDIDATE_VALID {
                    values[slot] += excess;
                    let rule = gear.of(slot).filter(|_| circuit.active).unwrap_or(&circuit);
                    derivatives[slot] += rule.derivative_scale * excess;
                }
            });
    }

    fn try_stamp_dispatch(
        &mut self,
        scratch: &mut StampScratch,
        circuit_voltages: &[f64],
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        #[cfg(feature = "frame-oracle")]
        if self
            .context
            .periodic_frame
            .as_deref()
            .is_some_and(|frame| !frame.interpreted())
        {
            return self.try_stamp_against_frame_oracle(scratch, circuit_voltages, mode);
        }
        self.try_stamp_route(scratch, circuit_voltages, mode)
    }

    fn try_stamp_route(
        &mut self,
        scratch: &mut StampScratch,
        circuit_voltages: &[f64],
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
        if self.fused_stamp_driver_is_active() {
            // The frame oracle's interpreted twin stamps program by program.
            #[cfg(feature = "frame-oracle")]
            if Self::interprets_periodic_frame(&self.context) {
                return self.scalar_stamp_in(scratch, circuit_voltages, mode);
            }
            return self.fused_stamp_in(scratch, circuit_voltages, mode);
        }
        self.scalar_stamp_in(scratch, circuit_voltages, mode)
    }

    /// Stamp under a periodic frame both on the compiled code and on an
    /// interpreted twin, and refuse any difference in the stamps, the frame's
    /// record or a variable a reader can observe: the differential test of
    /// the compiled frame. Never shipped.
    #[cfg(feature = "frame-oracle")]
    fn try_stamp_against_frame_oracle(
        &mut self,
        scratch: &mut StampScratch,
        circuit_voltages: &[f64],
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        type Stamps = (Vec<(usize, usize, f64)>, Vec<(usize, f64)>);
        fn run(
            device: &mut VerilogADevice,
            circuit_voltages: &[f64],
            mode: crate::vm::VerilogAEvaluationMode,
        ) -> (Result<(), VmError>, Stamps) {
            let mut scratch = StampScratch::default();
            let result = device.try_stamp_route(&mut scratch, circuit_voltages, mode);
            (result, (scratch.matrix, scratch.sources))
        }
        // Each stamp summed in the order it arrived, as a solver assembles it.
        // Only one of the two stamps the entries that are always zero.
        fn assembled(stamps: &Stamps) -> (Vec<((usize, usize), u64)>, Vec<(usize, u64)>) {
            let mut matrix = std::collections::BTreeMap::<(usize, usize), f64>::new();
            for &(row, column, value) in stamps.0.iter().filter(|entry| entry.2 != 0.0) {
                *matrix.entry((row, column)).or_default() += value;
            }
            let mut rhs = std::collections::BTreeMap::<usize, f64>::new();
            for &(row, value) in &stamps.1 {
                *rhs.entry(row).or_default() += value;
            }
            (
                matrix
                    .into_iter()
                    .map(|(at, value)| (at, value.to_bits()))
                    .collect(),
                rhs.into_iter()
                    .map(|(at, value)| (at, value.to_bits()))
                    .collect(),
            )
        }
        let mut interpreted = self.clone();
        if let Some(frame) = interpreted.context.periodic_frame.as_deref_mut() {
            frame.set_interpreted(true);
        }
        let (compiled_result, compiled) = run(self, circuit_voltages, mode);
        let (interpreted_result, by_interpreter) = run(&mut interpreted, circuit_voltages, mode);
        let differences = match (&compiled_result, &interpreted_result) {
            (Ok(()), Ok(())) => {
                let mut differences = Vec::new();
                if assembled(&compiled) != assembled(&by_interpreter) {
                    differences.push(format!(
                        "stamps: compiled {:?}, interpreted {:?}",
                        compiled, by_interpreter
                    ));
                }
                let bits = |device: &VerilogADevice| {
                    device
                        .context
                        .variables
                        .iter()
                        .map(|value| value.to_bits())
                        .collect::<Vec<_>>()
                };
                if self.native_model.publishes_observable_variables() {
                    if bits(self) != bits(&interpreted) {
                        differences.push(format!(
                            "variables: compiled {:?}, interpreted {:?}",
                            self.context.variables, interpreted.context.variables
                        ));
                    }
                } else {
                    // A CFG image publishes only the variables its equations
                    // read, so the rest are compared as a reader sees them,
                    // through the observation pass: every name a reader can
                    // observe, which leaves out the derivative shadows and
                    // branch guards internal to the interpreter.
                    let observable = |device: &VerilogADevice| {
                        device
                            .context
                            .variables
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| {
                                self.model.variable_names.get(*index).is_some_and(|name| {
                                    crate::jit::plan_builder::native_assignment_root_is_externally_observable(
                                        name,
                                    )
                                })
                            })
                            .map(|(index, value)| (index, value.to_bits()))
                            .collect::<Vec<_>>()
                    };
                    let mut observed = self.clone();
                    let observation = match self.frame_oracle_artifact.as_deref() {
                        Some(artifact) => observed.observe_variables(artifact),
                        None => Err(VmError::InvalidRuntimeConfiguration(
                            "the frame oracle observes a CFG image's variables through the \
                             canonical artifact, which this instance was built without"
                                .into(),
                        )),
                    };
                    match observation {
                        Ok(()) if observable(&observed) != observable(&interpreted) => {
                            let named: Vec<String> = observable(&observed)
                                .into_iter()
                                .zip(observable(&interpreted))
                                .filter(|(compiled, by_interpreter)| compiled != by_interpreter)
                                .map(|((index, compiled), (_, by_interpreter))| {
                                    format!(
                                        "{}: compiled {}, interpreted {}",
                                        self.model
                                            .variable_names
                                            .get(index)
                                            .map_or("?", |name| name.as_str()),
                                        f64::from_bits(compiled),
                                        f64::from_bits(by_interpreter)
                                    )
                                })
                                .collect();
                            differences.push(format!("observed variables: {}", named.join("; ")));
                        }
                        Ok(()) => {}
                        Err(error) => differences.push(format!("observation: {error}")),
                    }
                }
                let record = |device: &VerilogADevice| {
                    format!(
                        "{:?}",
                        device
                            .context
                            .periodic_frame
                            .as_deref()
                            .map(|frame| &frame.record)
                    )
                };
                if record(self) != record(&interpreted) {
                    differences.push(format!(
                        "record: compiled {}, interpreted {}",
                        record(self),
                        record(&interpreted)
                    ));
                }
                differences
            }
            (Err(_), Err(_)) => Vec::new(),
            _ => vec![format!(
                "results: compiled {compiled_result:?}, interpreted {interpreted_result:?}"
            )],
        };
        assert!(
            differences.is_empty(),
            "frame oracle: instance '{}' of '{}' differs under {mode:?}:\n{}",
            self.name,
            self.model.name,
            differences.join("\n")
        );
        compiled_result?;
        scratch.matrix.extend(compiled.0);
        scratch.sources.extend(compiled.1);
        Ok(())
    }

    /// Whether stamping dispatches the fused whole-model driver rather than
    /// one call per contribution and per derivative.
    ///
    /// Public because the browser qualification gate asserts it: a probe that
    /// quietly fell back to the per-entry path would still produce the right
    /// numbers, and would report a fused dispatch it never made.
    pub fn fused_stamp_driver_is_active(&self) -> bool {
        #[cfg(feature = "native")]
        {
            self.native_model.stamp_kernel_is_eligible()
        }
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        {
            self.wasm_jit_model.stamp_kernel_is_eligible()
        }
        #[cfg(all(
            not(feature = "native"),
            not(all(feature = "wasm-jit", target_arch = "wasm32"))
        ))]
        {
            false
        }
    }

    /// Stamp through a fused whole-model driver.
    ///
    /// One dispatch evaluates the assignment pass, every contribution and
    /// every Jacobian entry. Only the dispatch is backend-specific: both
    /// backends publish contributions into the context and write the same
    /// flat, model-order Jacobian array, so the algebra that decides what the
    /// solver actually sees exists once. The backends already share their
    /// fusion predicate; sharing this too is what keeps that agreement
    /// meaningful.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn fused_stamp_in(
        &mut self,
        scratch: &mut StampScratch,
        circuit_voltages: &[f64],
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_evaluation(mode);
        let model = &self.model;
        let stamp_count = model.stamp_programs.len();

        #[cfg(feature = "native")]
        {
            let native = self.native_model.as_ref();
            let expected_jacobians = native.plan_stats().jacobian_entry_points;
            if self.fused_program_active.len() != stamp_count {
                return Err(VmError::NativeJit(format!(
                    "native fused-stamp flags do not match compiled model shape ({}/{stamp_count}); no interpreter fallback",
                    self.fused_program_active.len()
                )));
            }

            let context = &mut self.context;
            context.prepare_indexed_currents(stamp_count);
            if context.variables.len() < model.num_variables {
                context.variables.resize(model.num_variables, 0.0);
            }
            Self::ensure_native_prelude_slots(context, native)?;
            Self::validate_native_storage(context, native)?;
            Self::validate_native_terminal_pair_table(context, native.num_terminals)?;
            Self::validate_native_prior_currents(context, native.assignment_prior_currents())?;
            Self::validate_native_branch_unknowns(context, native.assignment_branch_unknowns())?;
            Self::validate_native_branch_unknowns(context, native.stamp_kernel_branch_unknowns())?;

            scratch.jacobians.clear();
            scratch.jacobians.resize(expected_jacobians, 0.0);
            let ctx = crate::native::EvalContext::from_vm_context(context);
            let io = NativeStampKernelIo {
                program_active: self.fused_program_active.as_ptr(),
                jacobians: scratch.jacobians.as_mut_ptr(),
            };
            let vars = context.variables.evaluation_ptr();
            ctx.clear_runtime_error();
            if !native.run_stamp_kernel(&ctx, vars, &io) {
                return Err(VmError::NativeJit(
                    "native JIT image is missing its fused stamp entry; no interpreter fallback"
                        .into(),
                ));
            }
            if let Some(error) = ctx.take_native_runtime_error() {
                return Err(Self::native_kernel_error_to_vm(model, error));
            }
        }

        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        {
            let expected_jacobians = model
                .stamp_programs
                .iter()
                .map(|stamp| stamp.jacobian_programs.len())
                .sum::<usize>();
            if self.fused_program_active.len() != stamp_count {
                return Err(VmError::WasmJit(format!(
                    "browser fused-stamp flags do not match compiled model shape ({}/{stamp_count}); no interpreter fallback",
                    self.fused_program_active.len()
                )));
            }

            self.context.prepare_indexed_currents(stamp_count);
            if self.context.variables.len() < model.num_variables {
                self.context.variables.resize(model.num_variables, 0.0);
            }

            scratch.jacobians.clear();
            scratch.jacobians.resize(expected_jacobians, 0.0);
            let wasm = std::sync::Arc::clone(&self.wasm_jit_model);
            let fused = wasm
                .run_fused_kernel(
                    &mut self.context,
                    &self.fused_program_active,
                    Some(&mut scratch.jacobians),
                )
                .map_err(VmError::WasmJit)?;
            if !fused {
                return Err(VmError::WasmJit(
                    "browser JIT module is missing its fused stamp entry; no interpreter fallback"
                        .into(),
                ));
            }
        }

        // Validate every driver result before any solver callback observes it,
        // then publish contribution currents for later simulator APIs.
        let finite = |values: &[f64]| values.iter().all(|value| value.is_finite());
        if !finite(&self.context.currents) || !finite(&scratch.jacobians) {
            self.refuse_non_finite_stamp(&scratch.jacobians)?;
        }
        let model = &self.model;
        let plan = &self.matrix_indices.stamped;
        for (program_idx, program) in plan.programs.iter().enumerate() {
            if let Some((pos, neg)) = program.current_pair
                && self.fused_program_active[program_idx] != 0
            {
                self.context
                    .set_branch_current(pos, neg, self.context.currents[program_idx]);
            }
        }
        #[cfg(feature = "native")]
        Self::run_post_assignment_pass(&mut self.context, model, self.native_model.as_ref())?;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        Self::run_post_assignment_pass(&mut self.context, model, self.wasm_jit_model.as_ref())?;

        let m = self.context.multiplicity;
        Self::buffer_structural_branches(
            model,
            &self.branch_active,
            &self.node_mapping,
            &self.internal_node_indices,
            &self.branch_current_indices,
            &self.matrix_indices.self_shorted_switches,
            &self.context.variables,
            &mut scratch.matrix,
            m,
        );

        for (program_idx, program) in plan.programs.iter().enumerate() {
            if self.fused_program_active[program_idx] == 0 {
                continue;
            }

            let scale = if program.is_current { m } else { 1.0 };
            let value = self.context.currents[program_idx];
            let mut eq_value = Self::finite_stamp_value(
                value * scale,
                model,
                program_idx,
                None,
                "scaled contribution",
            )?;

            for entry in &plan.entries[program.entries.clone()] {
                let deriv = Self::finite_stamp_value(
                    scratch.jacobians[entry.value] * scale,
                    model,
                    program_idx,
                    Some(entry.jacobian_idx),
                    "Jacobian",
                )?;

                if program.is_residual {
                    if entry.sign > 0.0 {
                        let x_col = Self::axis_value(&self.context, &entry.axis);
                        eq_value -= deriv * x_col;
                    }
                } else {
                    let x_col = Self::axis_value(&self.context, &entry.axis);
                    eq_value += entry.sign * deriv * x_col;
                }

                if let Some((row, col)) = entry.place {
                    scratch.matrix.push((row, col, entry.sign * deriv));
                }
            }

            eq_value = Self::finite_stamp_value(
                eq_value,
                model,
                program_idx,
                None,
                "equivalent source for contribution",
            )?;
            for &(row, sign) in &plan.sources[program.sources.clone()] {
                scratch.sources.push((row, sign * eq_value));
            }
        }
        self.validate_discontinuity_state()?;
        Ok(())
    }

    #[cfg(all(test, feature = "native", target_arch = "x86_64"))]
    fn try_stamp_scalar_with_mode(
        &mut self,
        circuit_voltages: &[f64],
        matrix_add: impl FnMut(usize, usize, f64),
        rhs_add: impl FnMut(usize, f64),
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        StampScratch::with(|scratch| {
            self.scalar_stamp_in(scratch, circuit_voltages, mode)?;
            scratch.publish(matrix_add, rhs_add);
            Ok(())
        })
    }

    fn scalar_stamp_in(
        &mut self,
        scratch: &mut StampScratch,
        circuit_voltages: &[f64],
        mode: crate::vm::VerilogAEvaluationMode,
    ) -> Result<(), VmError> {
        // Update context with the full solution (terminals, internal
        // nodes, and branch-current unknowns)
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_evaluation(mode);
        // Extract disjoint fields to satisfy borrow checker
        let context = &mut self.context;
        let model = &self.model;
        let matrix_indices = &self.matrix_indices;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();
        // Instance multiplicity: m parallel copies scale every flow
        // (current) stamp by m; potential and constraint rows stay
        // per-copy, as do probed currents and internal node voltages
        let m = context.multiplicity;

        #[cfg(feature = "native")]
        let dependencies = &native.jacobian_dependencies;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let dependencies = &wasm.jacobian_dependencies;
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        let dependencies = self
            .facts
            .jacobian_dependencies
            .get_or_init(|| linear::JacobianDependencies::for_vm(model));
        let coefficients = dependencies.prepare(false, &mut self.jacobian_cache, context);

        context.clear_currents();
        // Native snapshots hold a raw pointer into `currents` while values
        // push; pre-reserve so it never reallocates mid-pass
        context.currents.reserve(model.stamp_programs.len());

        let mut vm = Vm::new(context);
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        {
            vm.stack = std::mem::take(&mut scratch.operands);
            vm.locals = std::mem::take(&mut scratch.locals);
        }
        Self::run_assignment_pass(
            &mut vm,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;

        // Buffer structural branch stamps with the computed entries. Nothing
        // is visible to the solver until every native/interpreter result and
        // post-current assignment has validated.
        Self::buffer_structural_branches(
            model,
            &self.branch_active,
            &self.node_mapping,
            &self.internal_node_indices,
            &self.branch_current_indices,
            &matrix_indices.self_shorted_switches,
            &vm.context.variables,
            &mut scratch.matrix,
            m,
        );

        for (program_idx, program) in model.stamp_programs.iter().enumerate() {
            if !self
                .program_active
                .get(program_idx)
                .copied()
                .unwrap_or(true)
            {
                vm.context.currents.push(0.0);
                continue;
            }

            // Compute the contribution value (branch current for current
            // contributions, source voltage for potential contributions).
            vm.context.derivative_column = crate::vm::DerivativeColumn::Value;
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            let prefix = self
                .stamp_prefixes
                .as_ref()
                .map(|entries| &entries[program_idx]);
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            let value = vm_prefix::run(&mut vm, &program.value_program, prefix.map(|p| p.value))?;
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            let value = Self::run_value_program(
                &mut vm,
                &program.value_program,
                #[cfg(feature = "native")]
                native,
                #[cfg(feature = "native")]
                NativeValueEntry::StampValue(program_idx),
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                WasmJitExecutableEntry::StampValue(program_idx),
            )?;
            let value = Self::finite_result(value, || model.contribution_label(program_idx))?;

            let correction = if vm.context.evaluation_mode.limiting_enabled()
                && let Some(correction) = &program.limiter_correction
            {
                vm.context.derivative_column = crate::vm::DerivativeColumn::Limiter;
                Self::run_value_program(
                    &mut vm,
                    correction,
                    #[cfg(feature = "native")]
                    native,
                    #[cfg(feature = "native")]
                    NativeValueEntry::LimiterCorrection(program_idx),
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    wasm,
                    #[cfg(all(
                        not(feature = "native"),
                        feature = "wasm-jit",
                        target_arch = "wasm32"
                    ))]
                    WasmJitExecutableEntry::LimiterCorrection(program_idx),
                )?
            } else {
                0.0
            };
            let correction =
                Self::finite_result(correction, || format!("limiter correction {program_idx}"))?;

            // Probed currents stay per-copy; only the stamps scale
            vm.context.currents.push(value);
            if program.branch_ordinal.is_none()
                && let Some((pos, neg)) = Self::infer_current_terminal_pair(program)
            {
                vm.context.set_branch_current(pos, neg, value);
            }

            // Flow contributions of m parallel copies inject m times the
            // per-copy current; potential and constraint rows are per-copy
            let scale = if program.branch_ordinal.is_none() {
                m
            } else {
                1.0
            };

            // Companion model: solve A*x_new = z with the device linearized
            // at x_old.
            //
            // Current contributions: each KCL row receives the equivalent
            // current Ieq = I(x_old) - sum_col dI/dx_col * x_col_old and
            // the Jacobian stamps both KCL rows (entry sign tracks the row).
            //
            // Potential contributions: the branch row carries
            // V(p) - V(n) - E(x) = 0; the entries hold -dE/dx (sign -1)
            // and the RHS receives Eeq = E - sum dE/dx * x_old, which is
            // exactly value + sum(sign * deriv * x_old).
            let mut eq_value = Self::finite_result((value - correction) * scale, || {
                format!("scaled {}", model.contribution_label(program_idx))
            })?;

            for jacobian_entry in &matrix_indices.jacobian[program_idx] {
                let model_entry = &program.jacobian_programs[jacobian_entry.jacobian_idx];
                vm.context.derivative_column = (&model_entry.col_axis).into();
                let deriv =
                    coefficients.derivative(program_idx, jacobian_entry.jacobian_idx, || {
                        #[cfg(not(any(
                            feature = "native",
                            all(feature = "wasm-jit", target_arch = "wasm32")
                        )))]
                        return vm_prefix::run(
                            &mut vm,
                            &model_entry.program,
                            prefix.and_then(|p| {
                                p.jacobians.get(jacobian_entry.jacobian_idx).copied()
                            }),
                        );
                        #[cfg(any(
                            feature = "native",
                            all(feature = "wasm-jit", target_arch = "wasm32")
                        ))]
                        return Self::run_value_program(
                            &mut vm,
                            &model_entry.program,
                            #[cfg(feature = "native")]
                            native,
                            #[cfg(feature = "native")]
                            NativeValueEntry::Jacobian {
                                stamp: program_idx,
                                entry: jacobian_entry.jacobian_idx,
                            },
                            #[cfg(all(
                                not(feature = "native"),
                                feature = "wasm-jit",
                                target_arch = "wasm32"
                            ))]
                            wasm,
                            #[cfg(all(
                                not(feature = "native"),
                                feature = "wasm-jit",
                                target_arch = "wasm32"
                            ))]
                            WasmJitExecutableEntry::Jacobian {
                                stamp: program_idx,
                                entry: jacobian_entry.jacobian_idx,
                            },
                        );
                    })?;
                let deriv = Self::finite_result(deriv * scale, || {
                    format!("Jacobian {}:{}", program_idx, jacobian_entry.jacobian_idx)
                })?;

                // Accumulate the companion RHS term once per derivative
                // column. Current contributions (and indirect constraint
                // rows, which stamp the same way onto the branch row)
                // duplicate entries per row with +1/-1 signs: count only
                // the positive copy. Potential contributions carry single
                // -1-signed entries whose sign already encodes the
                // subtraction.
                match (program.branch_ordinal, program.indirect) {
                    (None, _) | (Some(_), true) => {
                        if model_entry.sign > 0.0 {
                            let x_col = Self::axis_value(vm.context, &model_entry.col_axis);
                            eq_value -= deriv * x_col;
                        }
                    }
                    (Some(_), false) => {
                        let x_col = Self::axis_value(vm.context, &model_entry.col_axis);
                        eq_value += model_entry.sign * deriv * x_col;
                    }
                }

                if let (Some(row), Some(col)) = (jacobian_entry.row, jacobian_entry.col) {
                    scratch.matrix.push((row, col, jacobian_entry.sign * deriv));
                }
            }

            eq_value = Self::finite_result(eq_value, || {
                format!(
                    "equivalent source for {}",
                    model.contribution_label(program_idx)
                )
            })?;

            // RHS: current contributions stamp -/+ Ieq at the KCL rows;
            // potential contributions stamp +Eeq at the branch row
            for entry in &matrix_indices.rhs[program_idx] {
                if let Some(row) = entry.node {
                    scratch.sources.push((row, entry.sign * eq_value));
                }
            }
        }
        #[cfg(feature = "native")]
        Self::run_post_assignment_pass(vm.context, model, native)?;
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        Self::run_post_assignment_pass(vm.context, model, wasm)?;
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        {
            // A failed pass drops its buffers without exposing any entries.
            vm.stack.clear();
            vm.locals.clear();
            scratch.operands = vm.stack;
            scratch.locals = vm.locals;
        }
        self.validate_discontinuity_state()?;
        Ok(())
    }

    /// Checked noise-source evaluation for callers that surface runtime
    /// model diagnostics instead of panicking or dropping sources. The
    /// processes that carry an `ac_stim` are not noise and are left out.
    pub fn try_noise_sources(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<Vec<EvaluatedNoiseSource>, VmError> {
        let mut sources = self.evaluate_scalar_sources(circuit_voltages, SourceAnalysis::Noise)?;
        // Only this scalar API folds the number of independent copies into
        // power. Process measurements already carry it in each gain. Scaling
        // and then undoing it can underflow or overflow a finite raw PSD.
        let m = self.context.multiplicity;
        if m != 1.0 {
            for source in &mut sources {
                let definition = self.model.noise_sources.get(source.process_id).ok_or(
                    VmError::InvalidInstruction("noise source has no compiled definition"),
                )?;
                let current = Self::noise_scales_as_current(
                    &self.model,
                    definition.is_current,
                    definition.branch_ordinal,
                    definition.program_idx,
                );
                let scaled = if current {
                    source.psd * m
                } else {
                    source.psd / m
                };
                source.psd = Self::finite_result(scaled, || {
                    format!("scaled noise source {} power", source.process_id)
                })?;
            }
        }
        Ok(sources)
    }

    /// Evaluate the model's noise sources at an operating point.
    ///
    /// PSDs come from the contribution expressions' `white_noise` /
    /// `flicker_noise` terms (amplitude-squared scaling folded in at
    /// compile time). Current-contribution sources inject across their
    /// node pair; potential-contribution sources inject at the branch
    /// row as a series EMF, so their PSD is in V²/Hz. Node ids follow the
    /// engine convention (0 = ground). Mode-disabled contributions
    /// contribute nothing.
    pub fn noise_sources(&mut self, circuit_voltages: &[f64]) -> Vec<EvaluatedNoiseSource> {
        self.try_noise_sources(circuit_voltages)
            .unwrap_or_else(|err| {
                panic!(
                    "Verilog-A device '{}' model '{}' noise evaluation failed: {}",
                    self.name, self.model.name, err
                )
            })
    }

    /// Whether a noise term is an ordinary KCL current injection. An
    /// indirect current constraint owns a branch unknown and its residual is
    /// stamped on that branch row, so it has the mapping and multiplicity
    /// convention of a potential contribution.
    fn noise_scales_as_current(
        model: &CompiledModel,
        is_current: bool,
        branch_ordinal: Option<usize>,
        program_idx: usize,
    ) -> bool {
        is_current
            && !(branch_ordinal.is_some()
                && model
                    .stamp_programs
                    .get(program_idx)
                    .is_some_and(|program| program.indirect))
    }

    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn assignment_step_reads_contribution_current(step: &AssignmentStep) -> bool {
        let program_reads_current = |program: &BytecodeProgram| {
            program
                .instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::PushCurrent(_, _)))
        };
        match step {
            AssignmentStep::Initialization { .. } => false,
            AssignmentStep::Task(task) => task.expressions().any(program_reads_current),
            AssignmentStep::Assign(assignment) => program_reads_current(&assignment.program),
            AssignmentStep::AssignIndexed { index, value, .. } => {
                program_reads_current(index) || program_reads_current(value)
            }
            AssignmentStep::Loop { condition, body } => {
                program_reads_current(condition)
                    || body
                        .iter()
                        .any(Self::assignment_step_reads_contribution_current)
            }
        }
    }

    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn validate_portable_noise_assignment_split(model: &CompiledModel) -> Result<(), VmError> {
        fn program_reads(program: &BytecodeProgram, out: &mut std::collections::HashSet<usize>) {
            for instruction in &program.instructions {
                match instruction {
                    Instruction::PushVariable(slot) => {
                        out.insert(*slot);
                    }
                    _ => {
                        if let Some((base, len, validity)) = instruction.dynamic_read() {
                            for start in std::iter::once(base).chain(validity) {
                                out.extend(start..start.saturating_add(len));
                            }
                        }
                    }
                }
            }
        }
        fn step_targets(step: &AssignmentStep, out: &mut std::collections::HashSet<usize>) {
            match step {
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(_) => {}
                AssignmentStep::Assign(assignment) => {
                    out.insert(assignment.var_index);
                }
                AssignmentStep::AssignIndexed { base, len, .. } => {
                    out.extend(*base..base.saturating_add(*len));
                }
                AssignmentStep::Loop { body, .. } => {
                    for step in body {
                        step_targets(step, out);
                    }
                }
            }
        }
        fn step_reads(step: &AssignmentStep, out: &mut std::collections::HashSet<usize>) {
            match step {
                AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Task(task) => task
                    .expressions()
                    .for_each(|program| program_reads(program, out)),
                AssignmentStep::Assign(assignment) => program_reads(&assignment.program, out),
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    program_reads(index, out);
                    program_reads(value, out);
                }
                AssignmentStep::Loop { condition, body } => {
                    program_reads(condition, out);
                    for step in body {
                        step_reads(step, out);
                    }
                }
            }
        }

        let Some(split) = model
            .assignment_steps
            .iter()
            .position(Self::assignment_step_reads_contribution_current)
        else {
            return Ok(());
        };
        let mut post_targets = std::collections::HashSet::new();
        for step in &model.assignment_steps[split..] {
            step_targets(step, &mut post_targets);
        }
        let mut pre_current_roots = std::collections::HashSet::new();
        for stamp in &model.stamp_programs {
            program_reads(&stamp.value_program, &mut pre_current_roots);
            if let Some(program) = &stamp.limiter_correction {
                program_reads(program, &mut pre_current_roots);
            }
        }
        loop {
            let before = pre_current_roots.len();
            for step in model.assignment_steps[..split].iter().rev() {
                let mut targets = std::collections::HashSet::new();
                step_targets(step, &mut targets);
                if targets
                    .iter()
                    .any(|target| pre_current_roots.contains(target))
                {
                    step_reads(step, &mut pre_current_roots);
                }
            }
            if pre_current_roots.len() == before {
                break;
            }
        }
        if let Some(slot) = post_targets.intersection(&pre_current_roots).copied().min() {
            let name = model
                .variable_names
                .get(slot)
                .map(SmolStr::as_str)
                .unwrap_or("<unnamed>");
            return Err(VmError::InvalidModel(format!(
                "assignment variable '{name}' (slot {slot}) depends on a contribution current but is required before contribution-current evaluation"
            )));
        }
        Ok(())
    }

    /// Checked noise-source evaluation path for callers that can surface
    /// runtime model diagnostics instead of panicking or dropping sources.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn evaluate_scalar_sources(
        &mut self,
        circuit_voltages: &[f64],
        analysis: SourceAnalysis,
    ) -> Result<Vec<EvaluatedNoiseSource>, VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_observation(self.noise_mode);

        let context = &mut self.context;
        let model = &self.model;
        let program_active = &self.program_active;
        let legacy_noise_artifact = model.noise_process_schema == 0;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();

        context.clear_currents();
        context.currents.reserve(model.stamp_programs.len());
        let mut vm = Vm::new(context);
        Self::run_assignment_pass(
            &mut vm,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        Self::populate_noise_current_probe_cache(
            &mut vm,
            model,
            program_active,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        Self::run_post_assignment_pass(
            vm.context,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;

        let circuit_node = |index: &StampIndex| -> usize {
            match index {
                StampIndex::Terminal(t) => self.node_mapping.get(*t).copied().unwrap_or(0),
                StampIndex::Internal(i) => self.internal_node_indices.get(*i).copied().unwrap_or(0),
                StampIndex::Branch(k) => self.branch_current_indices.get(*k).copied().unwrap_or(0),
                StampIndex::Ground => 0,
            }
        };

        let mut sources = Vec::with_capacity(model.noise_sources.len());
        for (idx, source) in model.noise_sources.iter().enumerate() {
            if !analysis.includes(source) {
                continue;
            }
            let active = if source.injections.is_empty() {
                program_active
                    .get(source.program_idx)
                    .copied()
                    .unwrap_or(true)
            } else {
                source.injections.iter().any(|injection| {
                    program_active
                        .get(injection.program_idx)
                        .copied()
                        .unwrap_or(true)
                })
            };
            if !active {
                continue;
            }
            let psd = Self::run_value_program(
                &mut vm,
                &source.psd_program,
                #[cfg(feature = "native")]
                native,
                #[cfg(feature = "native")]
                NativeValueEntry::NoisePsd(idx),
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                WasmJitExecutableEntry::NoisePsd(idx),
            )?;
            let psd = Self::noise_power(psd, &self.name, &self.negative_noise_reports, || {
                source
                    .name
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("noise{idx}"))
            })?;
            if psd == 0.0 {
                continue;
            }
            let scales_as_current = Self::noise_scales_as_current(
                model,
                source.is_current,
                source.branch_ordinal,
                source.program_idx,
            );
            let exponent = source
                .exponent_program
                .as_ref()
                .map(|program| {
                    Self::run_value_program(
                        &mut vm,
                        program,
                        #[cfg(feature = "native")]
                        native,
                        #[cfg(feature = "native")]
                        NativeValueEntry::NoiseExponent(idx),
                        #[cfg(all(
                            not(feature = "native"),
                            feature = "wasm-jit",
                            target_arch = "wasm32"
                        ))]
                        wasm,
                        #[cfg(all(
                            not(feature = "native"),
                            feature = "wasm-jit",
                            target_arch = "wasm32"
                        ))]
                        WasmJitExecutableEntry::NoiseExponent(idx),
                    )
                })
                .transpose()?
                .map(|value| Self::finite_result(value, || format!("noise source {idx} exponent")))
                .transpose()?;

            let (node_pos, node_neg) = match (scales_as_current, source.branch_ordinal) {
                (false, Some(ordinal)) => (
                    self.branch_current_indices
                        .get(ordinal)
                        .copied()
                        .unwrap_or(0),
                    0,
                ),
                _ => (circuit_node(&source.pos), circuit_node(&source.neg)),
            };

            sources.push(EvaluatedNoiseSource {
                // Pre-grouped cache artifacts did not persist a process id,
                // so serde initializes every source to zero. Give those
                // artifacts deterministic dense identities by source index.
                process_id: if legacy_noise_artifact {
                    idx
                } else {
                    source.process_id
                },
                node_pos,
                node_neg,
                psd,
                exponent,
                table: source.table.clone(),
                name: source
                    .name
                    .as_ref()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| format!("noise{idx}")),
            });
        }
        Ok(sources)
    }

    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn prepare_canonical_noise_operating_point(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<(), VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_observation(self.noise_mode);
        let context = &mut self.context;
        let model = &self.model;
        let program_active = &self.program_active;
        #[cfg(feature = "native")]
        let native = self.native_model.as_ref();
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        let wasm = self.wasm_jit_model.as_ref();
        context.clear_currents();
        context.currents.reserve(model.stamp_programs.len());
        let mut vm = Vm::new(context);
        Self::run_assignment_pass(
            &mut vm,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        Self::populate_noise_current_probe_cache(
            &mut vm,
            model,
            program_active,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )?;
        Self::run_post_assignment_pass(
            vm.context,
            model,
            #[cfg(feature = "native")]
            native,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm,
        )
    }

    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn prepare_canonical_noise_operating_point(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<(), VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_observation(self.noise_mode);
        let model = &self.model;
        let split = model
            .assignment_steps
            .iter()
            .position(Self::assignment_step_reads_contribution_current)
            .unwrap_or(model.assignment_steps.len());
        let context = &mut self.context;
        context.clear_currents();
        context.currents.reserve(model.stamp_programs.len());
        let mut vm = Vm::new(context);
        Self::execute_assignment_steps(
            &mut vm,
            &model.variable_names,
            &model.assignment_steps[..split],
        )?;
        Self::populate_noise_current_probe_cache(&mut vm, model, &self.program_active)?;
        Self::execute_assignment_steps(
            &mut vm,
            &model.variable_names,
            &model.assignment_steps[split..],
        )
    }

    /// Whether the module's equations read variable `slot`, directly or
    /// through the analog assignments that feed them.
    pub fn equations_read_variable(&self, slot: usize) -> bool {
        self.facts.equation_live_variables(&self.model).get(slot) == Some(&true)
    }

    /// Whether a `@(final_step)` body can change the module's equations: it
    /// writes a variable a contribution reads, directly or through other
    /// analog assignments. The event lowers to a guard that queries
    /// `analysis("__rspice_final_step")`, so the body feeds the equations
    /// exactly when an assignment the equations depend on reads that query.
    /// A body that only runs tasks (`$strobe`, `$fdisplay`) feeds none.
    pub fn final_step_feeds_equations(&self) -> bool {
        self.facts.final_step_feeds_equations(&self.model)
    }

    fn try_grouped_noise_processes_from_canonical_cfg(
        &mut self,
        circuit_voltages: &[f64],
        analysis: SourceAnalysis,
    ) -> Result<NoisePlan, VmError> {
        self.prepare_canonical_noise_operating_point(circuit_voltages)?;
        let multiplicity = self.context.multiplicity;
        if !multiplicity.is_finite() || multiplicity <= 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "noise multiplicity must be finite and positive, got {multiplicity}"
            )));
        }
        // Deliberately after the operating point above: when the model's own
        // body faults at the noise bias — an out-of-range array index, a
        // non-finite intermediate — that fault is the honest diagnostic, and
        // reporting a planning failure ahead of it would name the wrong
        // cause.
        let plan = match &self.canonical_noise_plan {
            CanonicalNoisePlan::Ready(plan) => std::sync::Arc::clone(plan),
            CanonicalNoisePlan::Unavailable(error) => {
                return Err(self.noise_not_compiled(&error.to_string(), &[]));
            }
            CanonicalNoisePlan::NotRequired => {
                return Err(VmError::InvalidModel(
                    "grouped-noise canonical runtime plan is missing".into(),
                ));
            }
        };
        let metadata = self.grouped_noise_metadata(&plan)?;
        if metadata.len() != self.model.noise_sources.len() {
            return Err(VmError::InvalidModel(
                "grouped-noise canonical runtime result shape changed after construction".into(),
            ));
        }
        let mut processes = Vec::with_capacity(metadata.len());
        let mut gains = Vec::new();
        for (expected, metadata) in metadata.into_iter().enumerate() {
            if metadata.process_id != expected {
                return Err(VmError::InvalidModel(format!(
                    "grouped-noise runtime process ID {} is not dense at {expected}",
                    metadata.process_id
                )));
            }
            let source = self.model.noise_sources.get(expected).ok_or_else(|| {
                VmError::InvalidModel("grouped-noise source index is outside model table".into())
            })?;
            if !metadata.active || source.injections.is_empty() || !analysis.includes(source) {
                continue;
            }
            let mut injections = Vec::with_capacity(source.injections.len());
            let mut injection_gains = Vec::with_capacity(source.injections.len());
            let mut any_active_injection = false;
            for (injection_index, injection) in source.injections.iter().enumerate() {
                let injection_active = self
                    .program_active
                    .get(injection.program_idx)
                    .copied()
                    .ok_or_else(|| {
                        VmError::InvalidModel(format!(
                            "noise process {expected} injection {injection_index} activation index {} is outside the model table",
                            injection.program_idx
                        ))
                    })?;
                if !injection_active {
                    continue;
                }
                // Activation is structural/control-flow activation of an
                // individual injection, not its numeric gain. A live zero
                // gain must still validate the source's raw PSD.
                any_active_injection = true;
                let (scales_as_current, node_pos, node_neg) =
                    self.noise_injection_rows((expected, injection_index), injection)?;
                let gain_scale = analysis.gain_scale(multiplicity, scales_as_current);
                injections.push(EvaluatedNoiseInjection {
                    node_pos,
                    node_neg,
                    gain: num_complex::Complex64::default(),
                });
                injection_gains.push(Some((
                    expected,
                    injection_index,
                    gain_scale * injection.rhs_sign,
                )));
            }
            if !any_active_injection {
                continue;
            }
            let name = source
                .name
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("noise{expected}"));
            let psd = Self::noise_power(
                metadata.psd,
                &self.name,
                &self.negative_noise_reports,
                || name.clone(),
            )?;
            if psd == 0.0 {
                continue;
            }
            let exponent = metadata
                .exponent
                .map(|value| {
                    Self::finite_result(value, || format!("noise process {expected} exponent"))
                })
                .transpose()?;
            processes.push(EvaluatedNoiseProcess {
                process_id: expected,
                psd,
                exponent,
                table: source.table.clone(),
                name,
                injections,
                operator_inputs: Vec::new(),
            });
            gains.extend(injection_gains);
        }
        Ok(NoisePlan {
            processes,
            gains,
            variable_seed: self.context.variables.to_vec(),
        })
    }

    /// Whether `injection`, the one `place` counts as `(process, injection)`,
    /// is a current of the instance rather than an equation of a branch, and
    /// the circuit's one-based rows it enters with its gain and against it.
    fn noise_injection_rows(
        &self,
        (process, index): (usize, usize),
        injection: &crate::codegen::CompiledNoiseInjection,
    ) -> Result<(bool, usize, usize), VmError> {
        let outside = |endpoint: String| {
            VmError::InvalidModel(format!(
                "noise process {process} injection {index} {endpoint} is outside the device mapping"
            ))
        };
        if !matches!(injection.rhs_sign, -1.0 | 1.0) {
            return Err(VmError::InvalidModel(format!(
                "noise process {process} injection {index} RHS sign must be +1 or -1, got {}",
                injection.rhs_sign
            )));
        }
        let scales_as_current = Self::noise_scales_as_current(
            &self.model,
            injection.is_current,
            injection.branch_ordinal,
            injection.program_idx,
        );
        let row = |index: &StampIndex| {
            let (kind, at, rows) = match index {
                StampIndex::Terminal(terminal) => ("terminal", *terminal, &self.node_mapping[..]),
                StampIndex::Internal(node) => {
                    ("internal node", *node, &self.internal_node_indices[..])
                }
                StampIndex::Branch(branch) => ("branch", *branch, &self.branch_current_indices[..]),
                StampIndex::Ground => return Ok(0),
            };
            rows.get(at)
                .copied()
                .ok_or_else(|| outside(format!("{kind} {at}")))
        };
        Ok(match (scales_as_current, injection.branch_ordinal) {
            (false, Some(ordinal)) => (false, row(&StampIndex::Branch(ordinal))?, 0),
            _ => (
                scales_as_current,
                row(&injection.pos)?,
                row(&injection.neg)?,
            ),
        })
    }

    /// How the module's equations, and the inputs of the operators its
    /// periodic frame carries, move with the output of the frame's `site`,
    /// where `outputs` are supplied: read along a noise process that moves the
    /// site's input. The derivatives along an unknown tell it only of a site
    /// whose input reads one. `None` when no noise moves the input.
    ///
    /// The gains of one process with the site's output moving by one for each
    /// unit of it, less the same gains with the output held, are what the
    /// output does. A gain is linear in its derivatives, so that is exact, and
    /// it holds whether or not the process is on at this point.
    pub fn try_periodic_output_partials(
        &mut self,
        circuit_voltages: &[f64],
        outputs: &[f64],
        site: usize,
    ) -> Result<Option<PeriodicOutputPartials>, VmError> {
        self.require_compiled_noise()?;
        self.set_periodic_operator_outputs(outputs, None);
        self.prepare_canonical_noise_operating_point(circuit_voltages)?;
        let variable_seed = self.context.variables.to_vec();
        let model = std::sync::Arc::clone(&self.model);
        let mut failed = None;
        for (process, source) in model.noise_sources.iter().enumerate() {
            if !SourceAnalysis::Noise.includes(source) {
                continue;
            }
            let mut injections = Vec::new();
            let mut gains = Vec::new();
            for (index, injection) in source.injections.iter().enumerate() {
                if self.program_active.get(injection.program_idx) != Some(&true) {
                    continue;
                }
                let (current, node_pos, node_neg) =
                    self.noise_injection_rows((process, index), injection)?;
                injections.push(EvaluatedNoiseInjection {
                    node_pos,
                    node_neg,
                    gain: num_complex::Complex64::default(),
                });
                // The copies of the instance move together with the output.
                let copies = if current {
                    self.context.multiplicity
                } else {
                    1.0
                };
                gains.push(Some((process, index, injection.rhs_sign * copies)));
            }
            let plan = NoisePlan {
                processes: vec![EvaluatedNoiseProcess {
                    process_id: process,
                    psd: 1.0,
                    exponent: None,
                    table: None,
                    name: String::new(),
                    injections,
                    operator_inputs: Vec::new(),
                }],
                gains,
                variable_seed: variable_seed.clone(),
            };
            let held = match self.output_gains(&plan, outputs, None) {
                Ok(held) => held,
                Err(error) => {
                    failed.get_or_insert(error);
                    continue;
                }
            };
            if !held.inputs.contains_key(&(site, process)) {
                continue;
            }
            let moved = self.output_gains(&plan, outputs, Some(site))?;
            let mut equations = Vec::new();
            for (held, moved) in held.injections.iter().zip(&moved.injections) {
                let gain = moved.gain - held.gain;
                for (row, sign) in [(held.node_pos, -1.0), (held.node_neg, 1.0)] {
                    if row != 0 {
                        equations.push((row - 1, sign * gain.re, sign * gain.im));
                    }
                }
            }
            let inputs = moved
                .inputs
                .iter()
                .filter(|((_, along), _)| *along == process)
                .map(|(&(reader, along), &partial)| {
                    let held = held.inputs.get(&(reader, along)).copied().unwrap_or(0.0);
                    (reader, partial - held)
                })
                .collect();
            return Ok(Some(PeriodicOutputPartials { equations, inputs }));
        }
        failed.map_or(Ok(None), Err)
    }

    /// The gains of `plan`'s process with the frame's operators at `outputs`,
    /// the `seeded` one's moving with it: a current in the real part, a charge
    /// in the imaginary one.
    fn output_gains(
        &mut self,
        plan: &NoisePlan,
        outputs: &[f64],
        seeded: Option<usize>,
    ) -> Result<OutputGains, VmError> {
        self.set_periodic_operator_outputs(outputs, seeded);
        let (entries, gains) = self.linearize_noise_gains(plan)?;
        let inputs = self
            .periodic_operator_record()
            .map(|record| record.noise_partials.clone())
            .unwrap_or_default();
        let noise =
            crate::small_signal::SmallSignalNoise::new(plan.processes.clone(), entries, gains);
        if !noise.gains_are_affine() {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "a noise gain of Verilog-A module '{}' is more than a current and a charge",
                self.model.name
            )));
        }
        // One radian a second, where `a + jω·b` is `a + j·b`.
        let injections = noise
            .processes_at(std::f64::consts::TAU.recip())?
            .into_iter()
            .flat_map(|process| process.injections)
            .collect();
        Ok(OutputGains { injections, inputs })
    }

    /// Evaluate coherent, frequency-dependent injections for every
    /// syntactic Verilog-A noise process at one frequency: the measurement of
    /// [`Self::try_small_signal_noise`], evaluated there.
    pub fn try_noise_processes_at_frequency(
        &mut self,
        circuit_voltages: &[f64],
        frequency_hz: f64,
    ) -> Result<Vec<EvaluatedNoiseProcess>, VmError> {
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "noise frequency must be finite and nonnegative, got {frequency_hz}"
            )));
        }
        self.try_small_signal_noise(circuit_voltages)?
            .processes_at(frequency_hz)
    }

    /// This instance's noise processes at `circuit_voltages`, measured once
    /// for every frequency; see [`crate::small_signal::SmallSignalNoise`].
    ///
    /// Each process's power, exponent and table come from the operating point,
    /// through the model's compiled entries (the bytecode in a build without
    /// a JIT backend). Each injection gain is its gain entry, run with every
    /// operator action cut exactly as [`Self::try_small_signal_model`] cuts
    /// the Jacobian, so a gain shaped by `ddt`, `idt`, `laplace_*`, `zi_*` or
    /// `absdelay` carries that shaping as a closed form.
    pub fn try_small_signal_noise(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<crate::small_signal::SmallSignalNoise, VmError> {
        let plan = self.noise_plan(circuit_voltages, SourceAnalysis::Noise)?;
        self.measure_noise_plan(plan)
    }

    /// Whether the module drives an `ac_stim`.
    pub fn has_ac_stimulus(&self) -> bool {
        self.model
            .noise_sources
            .iter()
            .any(|source| source.ac_quadrature.is_some())
    }

    /// This instance's `ac_stim` injections at `circuit_voltages`, measured
    /// once for every frequency, the way [`Self::try_small_signal_noise`]
    /// measures a noise process's gains.
    pub fn try_ac_stimulus(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<crate::small_signal::AcStimulus, VmError> {
        let mut plan = self.noise_plan(circuit_voltages, SourceAnalysis::Ac)?;
        // Apply the signed copy count to the transfer at the requested
        // frequency. A large gain can be attenuated by a filter first.
        let scales = plan
            .gains
            .iter_mut()
            .flatten()
            .map(|(_, _, scale)| std::mem::replace(scale, 1.0))
            .collect::<Vec<_>>();
        crate::small_signal::AcStimulus::new(
            self.measure_noise_plan(plan)?,
            scales,
            &self.model.noise_sources,
        )
    }

    /// Measure the gains of `plan`'s processes; see
    /// [`Self::try_small_signal_noise`].
    fn measure_noise_plan(
        &mut self,
        mut plan: NoisePlan,
    ) -> Result<crate::small_signal::SmallSignalNoise, VmError> {
        let (entries, gains) = self.linearize_noise_gains(&plan)?;
        self.take_noise_into_operators(&mut plan.processes)?;
        Ok(crate::small_signal::SmallSignalNoise::new(
            plan.processes,
            entries,
            gains,
        ))
    }

    /// Each injection's entry among the gains of `plan`, and those gains.
    fn linearize_noise_gains(
        &mut self,
        plan: &NoisePlan,
    ) -> Result<(Vec<Option<usize>>, crate::small_signal::SmallSignalModel), VmError> {
        let (programs, entries) = plan.gain_entries();
        let gains = if programs.is_empty() {
            crate::small_signal::SmallSignalModel::empty()
        } else {
            let positions = (0..programs.len()).map(|entry| (entry, 0)).collect();
            self.measure_noise_gains(&plan.variable_seed, &programs, |base, run, transfer| {
                let dynamics =
                    crate::small_signal::SmallSignalDynamics::measure(base, run, transfer)?;
                crate::small_signal::SmallSignalModel::assemble(
                    positions,
                    base.entries.clone(),
                    dynamics,
                )
            })?
        };
        Ok((entries, gains))
    }

    /// Give each of `processes` what it adds to the inputs of the operators a
    /// periodic frame carries, as the gains just measured recorded it.
    ///
    /// The `m` parallel copies of an instance are one instance here, whose
    /// operator holds the mean of theirs, so each copy's own unit train adds
    /// `1/m` of itself and all of them together `1/sqrt(m)`.
    fn take_noise_into_operators(
        &self,
        processes: &mut [EvaluatedNoiseProcess],
    ) -> Result<(), VmError> {
        let Some(record) = self.periodic_operator_record() else {
            return Ok(());
        };
        if record.noisy_parameter.is_some() {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "a noise source of Verilog-A module '{}' moves the initial condition, the \
                 modulus or the delay of an operator, which a periodic analysis holds",
                self.model.name
            )));
        }
        if let Some((&(_, process), partial)) = record
            .noise_partials
            .iter()
            .find(|(_, partial)| !partial.is_finite())
        {
            return Err(VmError::InvalidNumericResult(format!(
                "noise process {process} adds {partial} to the input of an operator"
            )));
        }
        let scale = self.context.multiplicity.sqrt().recip();
        for process in processes {
            process.operator_inputs = record
                .noise_partials
                .iter()
                .filter(|&(&(_, id), &partial)| id == process.process_id && partial != 0.0)
                .map(|(&(site, _), &partial)| (site, partial * scale))
                .collect();
        }
        Ok(())
    }

    /// The noise processes at `circuit_voltages` before their gains.
    ///
    /// Routed on whether a plan is *required*, not on whether one was built:
    /// an instance whose plan could not be built stays on the grouped path
    /// and reports why, instead of quietly taking the scalar one.
    fn noise_plan(
        &mut self,
        circuit_voltages: &[f64],
        analysis: SourceAnalysis,
    ) -> Result<NoisePlan, VmError> {
        self.require_compiled_noise()?;
        // Both plans can replay gains from a saved variable image. Take
        // that image after declaration and analog initialization.
        self.try_initialize_analysis()?;
        if self.canonical_noise_plan.is_required() {
            self.try_grouped_noise_processes_from_canonical_cfg(circuit_voltages, analysis)
        } else {
            self.scalar_noise_plan(circuit_voltages, analysis)
        }
    }

    /// Each grouped process's metadata at the operating point the context
    /// holds, from the model image's compiled metadata entry.
    #[cfg(feature = "native")]
    fn grouped_noise_metadata(
        &mut self,
        plan: &CanonicalNoiseRuntimePlan,
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        use crate::native::NativeNoiseMetadataEntry;
        let native = std::sync::Arc::clone(&self.native_model);
        let outputs = match &native.noise_entries().metadata {
            NativeNoiseMetadataEntry::Compiled { outputs, .. } => *outputs,
            NativeNoiseMetadataEntry::Refused(refusal) => {
                return Err(self.noise_not_compiled(&refusal.detail, &refusal.operators));
            }
            NativeNoiseMetadataEntry::Absent => {
                return Err(
                    self.noise_not_compiled("the image has no grouped-noise metadata entry", &[])
                );
            }
        };
        let reads = &native.noise_entries().reads.metadata;
        Self::validate_native_storage(&self.context, &native)?;
        Self::validate_native_current_pairs(
            &self.context,
            native.num_terminals,
            &reads.current_pairs,
        )?;
        Self::validate_native_prior_currents(&self.context, &reads.prior_currents)?;
        Self::validate_native_branch_unknowns(&self.context, &reads.branch_unknowns)?;
        let mut variables = self.noise_metadata_variables(outputs);
        let ctx = crate::native::EvalContext::from_vm_context(&mut self.context);
        ctx.clear_runtime_error();
        native.run_noise_metadata(&ctx, &mut variables);
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        self.read_noise_metadata(plan, &variables)
    }

    /// [`Self::grouped_noise_metadata`] on the browser JIT.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn grouped_noise_metadata(
        &mut self,
        plan: &CanonicalNoiseRuntimePlan,
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        use crate::wasm_jit::WasmJitNoiseMetadata;
        let wasm = std::sync::Arc::clone(&self.wasm_jit_model);
        let outputs = match wasm.noise_metadata() {
            WasmJitNoiseMetadata::Compiled { outputs, .. } => *outputs,
            WasmJitNoiseMetadata::Refused(refusal) => {
                return Err(self.noise_not_compiled(&refusal.detail, &refusal.operators));
            }
            WasmJitNoiseMetadata::Absent => {
                return Err(
                    self.noise_not_compiled("the module has no grouped-noise metadata export", &[])
                );
            }
        };
        let mut variables = self.noise_metadata_variables(outputs);
        wasm.run_noise_metadata(&mut self.context, &mut variables)
            .map_err(VmError::WasmJit)?;
        self.read_noise_metadata(plan, &variables)
    }

    /// [`Self::grouped_noise_metadata`] in a build without a JIT backend.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    fn grouped_noise_metadata(
        &mut self,
        plan: &CanonicalNoiseRuntimePlan,
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        plan.evaluate(&mut self.context)
    }

    /// Refuse to measure this module's noise, before anything is measured,
    /// when its image could not compile the noise replay or a gain, which
    /// both routes read. The grouped route refuses for its own metadata.
    #[cfg(feature = "native")]
    fn require_compiled_noise(&self) -> Result<(), VmError> {
        match &self.native_model.noise_entries().refused {
            Some(detail) => Err(self.noise_not_compiled(detail, &[])),
            None => Ok(()),
        }
    }

    /// [`Self::require_compiled_noise`] on the browser JIT.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn require_compiled_noise(&self) -> Result<(), VmError> {
        match self.wasm_jit_model.noise_refused() {
            Some(detail) => Err(self.noise_not_compiled(detail, &[])),
            None => Ok(()),
        }
    }

    /// [`Self::require_compiled_noise`] in a build without a JIT backend,
    /// which interprets every part of a noise measurement.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    fn require_compiled_noise(&self) -> Result<(), VmError> {
        Ok(())
    }

    /// The refusal of a noise analysis of this module, part of whose noise
    /// measurement could not be compiled for the reason `detail`. The detail
    /// names compiler internals, so it goes to the debug log and the refusal
    /// names only the module and the analog `operators` its noise reads.
    fn noise_not_compiled(&self, detail: &str, operators: &[String]) -> VmError {
        log::debug!(
            "[noise] Model '{}' has no compiled noise measurement: {detail}",
            self.model.name
        );
        VmError::NoiseNotCompiled {
            module: self.model.name.to_string(),
            operators: operators.to_vec(),
        }
    }

    /// The variable array a compiled metadata entry runs on: the operating
    /// point's variables with each event-controlled one at its accepted value,
    /// which is what the canonical function reads for it, and room past them
    /// for the `outputs` the entry publishes.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn noise_metadata_variables(&self, outputs: usize) -> Vec<f64> {
        let mut variables = Vec::with_capacity(self.model.num_variables + outputs);
        variables.extend_from_slice(&self.context.variables);
        variables.resize(self.model.num_variables, 0.0);
        for (&slot, &accepted) in self
            .model
            .event_state_variables
            .iter()
            .zip(self.context.accepted_event_variables())
        {
            variables[slot] = accepted;
        }
        variables.resize(self.model.num_variables + outputs, 0.0);
        variables
    }

    /// The processes a compiled metadata entry published into `variables`.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    fn read_noise_metadata(
        &self,
        plan: &CanonicalNoiseRuntimePlan,
        variables: &[f64],
    ) -> Result<Vec<EvaluatedCanonicalNoiseProcess>, VmError> {
        let base = self.model.num_variables;
        if variables.len() - base < CanonicalNoiseProcessValues::output_count(&plan.processes) {
            return Err(VmError::InvalidModel(
                "the compiled grouped-noise metadata publishes fewer outputs than the model's processes"
                    .into(),
            ));
        }
        plan.processes_from(|position| Ok(variables[base + position]))
    }

    /// Run each gain program of `gains` — `(process, injection, scale)` —
    /// with its operators cut, from `variable_seed`, and hand `measure` the
    /// zero-seed run, a runner for further seeds and the transfer of each
    /// cut. The instance's variables are restored whatever `measure` returns.
    fn measure_noise_gains<T>(
        &mut self,
        variable_seed: &[f64],
        gains: &[(usize, usize, f64)],
        measure: impl FnOnce(
            &crate::small_signal::Run,
            &mut dyn FnMut(crate::small_signal::Seed) -> Result<crate::small_signal::Run, VmError>,
            &dyn Fn(crate::small_signal::Cut) -> Result<crate::small_signal::Transfer, VmError>,
        ) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        use crate::small_signal::{Replay, Run, Seed, Transfer};

        let operating_point = self.context.variables.clone();
        let capture = self.needs_filter_readbacks();
        let mut replay = Replay::default();
        let probe = crate::ir::noise_probe_slot(&self.model.variable_names);
        // A periodic operator's physical drive and its isolated reference
        // need independent checks. Publish only the physical drive.
        let mut into_operators = [None, None];
        let mut run = |device: &mut Self, seed| -> Result<Run, VmError> {
            device.context.variables.clear();
            device.context.variables.extend_from_slice(variable_seed);
            device.context.begin_stateful_evaluation_with_tasks(false);
            let isolate = probe.is_some() && !matches!(seed, Seed::Zero | Seed::Readback);
            if let Some(slot) = probe {
                device.context.variables[slot] = f64::from(isolate);
            }
            device.context.small_signal_tape = Some(replay.begin(seed));
            let entries = Self::run_noise_gains(device, gains);
            let mut tape = *device
                .context
                .small_signal_tape
                .take()
                .expect("the tape stays installed for the run");
            replay.finish(&mut tape);
            let entries = entries?;
            if let Some(error) = tape.error {
                return Err(error);
            }
            tape.finish_entry(true);
            if !tape.capturing_readbacks()
                && let Some(record) = device.periodic_operator_record()
            {
                let first = into_operators[usize::from(isolate)]
                    .get_or_insert_with(|| record.noise_partials.clone());
                if *first != record.noise_partials {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "a noise source of Verilog-A module '{}' reaches the input of an operator \
                         through a gain that varies with frequency",
                        device.model.name
                    )));
                }
            }
            Ok(Run {
                entries,
                tape,
                probe_origin: Default::default(),
                scalable_inputs: None,
            })
        };
        let measured = (|| {
            if capture {
                run(self, Seed::Readback)?;
            }
            let mut base = run(self, Seed::Zero)?;
            if let Some(slot) = probe
                && !self.model.has_ddx
                && self.context.periodic_frame.is_none()
            {
                base.scalable_inputs = self.source_products(slot, gains, &mut base);
            }
            let laplace = self.context.laplace_filters.clone();
            let zi = self.context.zi_filters.clone();
            if probe.is_some() && !base.tape.cuts.is_empty() {
                let origin = run(self, Seed::Isolated)?;
                origin.check_layout(&base)?;
                if !origin.is_finite() {
                    return Err(VmError::InvalidNumericResult(
                        "non-finite isolated noise reference".into(),
                    ));
                }
                base.probe_origin = crate::small_signal::ProbeOrigin::Isolated(Box::new(origin));
            }
            measure(&base, &mut |seed| run(&mut *self, seed), &|cut| {
                Transfer::freeze(cut, &laplace, &zi)
            })
        })();
        if probe.is_some()
            && let Some(partials) = into_operators[0].take()
            && let Some(frame) = self.context.periodic_frame.as_deref_mut()
        {
            frame.record.noise_partials = partials;
        }
        self.context.small_signal_tape = None;
        self.context.variables.clone_from(&operating_point);
        measured
    }

    /// One run of the noise replay a gain reads, then every gain of `gains`,
    /// scaled, through the model image's compiled entries. Most compact
    /// models' gains read no variable at all, and then nothing is replayed.
    #[cfg(feature = "native")]
    fn run_noise_gains(
        device: &mut Self,
        gains: &[(usize, usize, f64)],
    ) -> Result<Vec<f64>, VmError> {
        let native = std::sync::Arc::clone(&device.native_model);
        let noise = native.noise_entries();
        let context = &mut device.context;
        Self::validate_native_storage(context, &native)?;
        let validate_reads =
            |context: &VmContext, reads: &crate::jit::model_plan::NoiseEntryReads| {
                Self::validate_native_current_pairs(
                    context,
                    native.num_terminals,
                    &reads.current_pairs,
                )?;
                Self::validate_native_prior_currents(context, &reads.prior_currents)?;
                Self::validate_native_branch_unknowns(context, &reads.branch_unknowns)
            };
        validate_reads(context, &noise.reads.replay)?;
        let ctx = crate::native::EvalContext::from_vm_context(context);
        ctx.clear_runtime_error();
        native.run_noise_replay(&ctx, context.variables.as_mut_ptr());
        if let Some(error) = ctx.take_native_runtime_error() {
            return Err(Self::native_runtime_error_to_vm(error));
        }
        gains
            .iter()
            .map(|&(source, injection, scale)| {
                let reads = noise
                    .reads
                    .gains
                    .get(source)
                    .and_then(|row| row.get(injection))
                    .ok_or(VmError::InvalidInstruction(
                        "noise gain names no compiled injection",
                    ))?;
                validate_reads(context, reads)?;
                let gain = native
                    .run_noise_gain(source, injection, &ctx, context.variables.as_ptr())
                    .ok_or(VmError::InvalidInstruction(
                        "noise gain names no compiled injection",
                    ))?;
                if let Some(error) = ctx.take_native_runtime_error() {
                    return Err(Self::native_runtime_error_to_vm(error));
                }
                Ok(gain * scale)
            })
            .collect()
    }

    /// [`Self::run_noise_gains`] on the browser JIT.
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    fn run_noise_gains(
        device: &mut Self,
        gains: &[(usize, usize, f64)],
    ) -> Result<Vec<f64>, VmError> {
        let wasm = std::sync::Arc::clone(&device.wasm_jit_model);
        wasm.run_noise_replay(&mut device.context)
            .map_err(VmError::WasmJit)?;
        gains
            .iter()
            .map(|&(source, injection, scale)| {
                let gain = wasm
                    .run_entry(
                        WasmJitExecutableEntry::NoiseGain { source, injection },
                        &mut device.context,
                    )
                    .map_err(VmError::WasmJit)?;
                Ok(gain * scale)
            })
            .collect()
    }

    /// [`Self::run_noise_gains`] in a build without a JIT backend: the
    /// bytecode, once per operating point.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    fn run_noise_gains(
        device: &mut Self,
        gains: &[(usize, usize, f64)],
    ) -> Result<Vec<f64>, VmError> {
        let live = std::sync::Arc::clone(
            device
                .facts
                .noise_gain_live_variables
                .get_or_init(|| noise_gain_live_variables(&device.model)),
        );
        let model = &device.model;
        let mut vm = Vm::new(&mut device.context);
        Self::replay_live_assignments(
            &mut vm,
            &model.variable_names,
            model.noise_assignment_replay(),
            &live,
        )?;
        gains
            .iter()
            .map(|&(source, injection, scale)| {
                let program = &model
                    .noise_sources
                    .get(source)
                    .and_then(|source| source.injections.get(injection))
                    .ok_or(VmError::InvalidInstruction(
                        "noise gain names no compiled injection",
                    ))?
                    .gain_program;
                vm.context.derivative_column = crate::vm::DerivativeColumn::Noise(source);
                let gain = vm.execute(program);
                vm.context.derivative_column = crate::vm::DerivativeColumn::Value;
                Ok(gain? * scale)
            })
            .collect()
    }

    /// Replay the numerical assignments `live` marks, as a small-signal
    /// evaluation replays them: no task runs and nothing is recorded.
    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    fn replay_live_assignments(
        vm: &mut Vm<'_>,
        names: &[SmolStr],
        steps: &[crate::codegen::AssignmentStep],
        live: &[bool],
    ) -> Result<(), VmError> {
        use crate::codegen::AssignmentStep;
        use crate::codegen::assignment_liveness::{AssignmentEffects, assignment_step_is_live};
        if live.is_empty() {
            return Ok(());
        }
        let execute_along = |vm: &mut Vm<'_>, slot: usize, program: &BytecodeProgram| {
            vm.context.derivative_column = names
                .get(slot)
                .map(|name| crate::vm::assignment_column(name))
                .unwrap_or_default();
            let value = vm.execute(program);
            vm.context.derivative_column = crate::vm::DerivativeColumn::Value;
            value
        };
        for step in steps {
            if !assignment_step_is_live(step, live, AssignmentEffects::SkipTasks) {
                continue;
            }
            match step {
                AssignmentStep::Task(_) | AssignmentStep::Initialization { .. } => {}
                AssignmentStep::Assign(assignment) => {
                    let value = execute_along(vm, assignment.var_index, &assignment.program)?;
                    *vm.context.variables.get_mut(assignment.var_index).ok_or(
                        VmError::InvalidInstruction(
                            "assignment target variable is outside runtime storage",
                        ),
                    )? = value;
                }
                AssignmentStep::AssignIndexed {
                    base,
                    len,
                    lower,
                    index,
                    value,
                    ..
                } => {
                    let slot = Vm::array_slot(vm.execute(index)?, *base, *len, *lower)?;
                    let value = execute_along(vm, *base, value)?;
                    *vm.context
                        .variables
                        .get_mut(slot)
                        .ok_or(VmError::InvalidInstruction(
                            "indexed assignment target is outside runtime storage",
                        ))? = value;
                }
                AssignmentStep::Loop { condition, body } => {
                    let mut until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
                    while vm.execute(condition)? != 0.0 {
                        Self::replay_live_assignments(vm, names, body, live)?;
                        until_poll -= 1;
                        if until_poll == 0 {
                            if rspice_veriloga_runtime::loop_abort::aborted() {
                                return Err(VmError::Aborted);
                            }
                            until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The processes, metadata and gain programs of a module without a
    /// grouped-noise plan: scalar sources from the selected backend.
    fn scalar_noise_plan(
        &mut self,
        circuit_voltages: &[f64],
        analysis: SourceAnalysis,
    ) -> Result<NoisePlan, VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        let variable_seed = self.context.variables.to_vec();
        let scalar_sources = self.evaluate_scalar_sources(circuit_voltages, analysis)?;
        let multiplicity = self.context.multiplicity;
        if !multiplicity.is_finite() || multiplicity <= 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "noise multiplicity must be finite and positive, got {multiplicity}"
            )));
        }
        let mut gains = Vec::new();

        let circuit_node = |index: &StampIndex| -> usize {
            match index {
                StampIndex::Terminal(terminal) => {
                    self.node_mapping.get(*terminal).copied().unwrap_or(0)
                }
                StampIndex::Internal(internal) => self
                    .internal_node_indices
                    .get(*internal)
                    .copied()
                    .unwrap_or(0),
                StampIndex::Branch(branch) => self
                    .branch_current_indices
                    .get(*branch)
                    .copied()
                    .unwrap_or(0),
                StampIndex::Ground => 0,
            }
        };

        let mut processes = Vec::with_capacity(scalar_sources.len());
        let legacy_noise_artifact = self.model.noise_process_schema == 0;
        for scalar in scalar_sources {
            let Some(source) = self.model.noise_sources.get(scalar.process_id) else {
                return Err(VmError::InvalidInstruction(
                    "evaluated noise process has no compiled definition",
                ));
            };
            if !legacy_noise_artifact && source.process_id != scalar.process_id {
                return Err(VmError::InvalidModel(format!(
                    "grouped-noise process table is not dense at index {}",
                    scalar.process_id
                )));
            }
            let source_scales_as_current = Self::noise_scales_as_current(
                &self.model,
                source.is_current,
                source.branch_ordinal,
                source.program_idx,
            );
            let mut injections = Vec::with_capacity(source.injections.len());
            let mut injection_gains = Vec::with_capacity(source.injections.len().max(1));
            if source.injections.is_empty() {
                // Backward-compatible cache migration: artifacts serialized
                // before grouped injections carried exactly one unit-gain
                // injection in the legacy source fields.
                let gain_scale = analysis.gain_scale(multiplicity, source_scales_as_current);
                let (node_pos, node_neg) = match (source_scales_as_current, source.branch_ordinal) {
                    (false, Some(ordinal)) => (
                        self.branch_current_indices
                            .get(ordinal)
                            .copied()
                            .unwrap_or(0),
                        0,
                    ),
                    _ => (circuit_node(&source.pos), circuit_node(&source.neg)),
                };
                injections.push(EvaluatedNoiseInjection {
                    node_pos,
                    node_neg,
                    gain: num_complex::Complex64::new(gain_scale, 0.0),
                });
                injection_gains.push(None);
            }
            for (injection_index, injection) in source.injections.iter().enumerate() {
                if !self
                    .program_active
                    .get(injection.program_idx)
                    .copied()
                    .unwrap_or(true)
                {
                    continue;
                }
                let injection_scales_as_current = Self::noise_scales_as_current(
                    &self.model,
                    injection.is_current,
                    injection.branch_ordinal,
                    injection.program_idx,
                );
                let gain_scale = analysis.gain_scale(multiplicity, injection_scales_as_current);
                if !matches!(injection.rhs_sign, -1.0 | 1.0) {
                    return Err(VmError::InvalidModel(format!(
                        "noise process {} injection RHS sign must be +1 or -1, got {}",
                        source.process_id, injection.rhs_sign
                    )));
                }
                let (node_pos, node_neg) =
                    match (injection_scales_as_current, injection.branch_ordinal) {
                        (false, Some(ordinal)) => (
                            self.branch_current_indices
                                .get(ordinal)
                                .copied()
                                .unwrap_or(0),
                            0,
                        ),
                        _ => (circuit_node(&injection.pos), circuit_node(&injection.neg)),
                    };
                injections.push(EvaluatedNoiseInjection {
                    node_pos,
                    node_neg,
                    gain: num_complex::Complex64::default(),
                });
                injection_gains.push(Some((
                    scalar.process_id,
                    injection_index,
                    gain_scale * injection.rhs_sign,
                )));
            }
            if injections.is_empty() {
                continue;
            }
            processes.push(EvaluatedNoiseProcess {
                process_id: scalar.process_id,
                psd: scalar.psd,
                exponent: scalar.exponent,
                table: scalar.table,
                name: scalar.name,
                injections,
                operator_inputs: Vec::new(),
            });
            gains.extend(injection_gains);
        }
        Ok(NoisePlan {
            processes,
            gains,
            variable_seed,
        })
    }

    /// The shaping of each noise process at `circuit_voltages`, as a
    /// descriptor driven by a unit noise input.
    ///
    /// The processes, and each one's injections, are the ones
    /// [`Self::try_noise_processes_at_frequency`] reports at the same
    /// voltages, in the same order, from the same operating point and
    /// activation. Reducing a realization's states out at `s = jω` gives that
    /// evaluation's injection gains at `ω/2π`, multiplicity and RHS sign
    /// included. Gains shaped by `laplace_*`, `idt` or a nested `ddt` carry
    /// those operators as states, and a state the unit input does not reach
    /// is omitted; gains shaped by `absdelay`, `zi_*` or `idtmod` refuse with
    /// [`VmError::NonRationalOperator`].
    ///
    /// Requires an AC or noise analysis type, as the per-frequency evaluation
    /// does.
    pub fn try_noise_process_realizations(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<Vec<crate::vm::NoiseProcessRealization>, VmError> {
        self.noise_realizations(circuit_voltages, false)?
            .into_iter()
            .map(|realization| {
                let crate::vm::TransientNoiseTransfer::Rational(descriptor) =
                    realization.descriptor
                else {
                    return Err(VmError::NonRationalOperator(crate::vm::ABSDELAY));
                };
                Ok(crate::vm::NoiseProcessRealization {
                    process_id: realization.process_id,
                    descriptor,
                    injections: realization.injections,
                })
            })
            .collect()
    }

    /// Like [`Self::try_noise_process_realizations`], retaining non-rational
    /// operator calls for time-domain rendering instead of reducing them to
    /// a pole-zero descriptor.
    pub fn try_transient_noise_process_realizations(
        &mut self,
        circuit_voltages: &[f64],
    ) -> Result<Vec<crate::vm::NoiseProcessRealization<crate::vm::TransientNoiseTransfer>>, VmError>
    {
        self.noise_realizations(circuit_voltages, true)
    }

    fn noise_realizations(
        &mut self,
        circuit_voltages: &[f64],
        transient: bool,
    ) -> Result<Vec<crate::vm::NoiseProcessRealization<crate::vm::TransientNoiseTransfer>>, VmError>
    {
        use crate::small_signal::{Calls, Place, SmallSignalDynamics};
        use crate::vm::{DescriptorIndex, TransientNoiseTransfer};

        let plan = self.noise_plan(circuit_voltages, SourceAnalysis::Noise)?;
        let (programs, entries) = plan.gain_entries();
        // The process, and the injection's position in it, of each measured
        // gain.
        let mut owners = Vec::with_capacity(programs.len());
        let mut slots = entries.iter();
        for (process, evaluated) in plan.processes.iter().enumerate() {
            for position in 0..evaluated.injections.len() {
                if let Some(Some(_)) = slots.next() {
                    owners.push((process, position));
                }
            }
        }
        let measured = if programs.is_empty() {
            None
        } else {
            Some(self.measure_noise_gains(
                &plan.variable_seed,
                &programs,
                |base, run, transfer| {
                    let dynamics = SmallSignalDynamics::measure(base, &mut *run, transfer)?;
                    let calls = if dynamics.is_capacitive() {
                        None
                    } else {
                        Some(Calls::measure(base, run, transfer)?)
                    };
                    Ok((base.entries.clone(), dynamics, calls))
                },
            )?)
        };
        let mut realizations = Vec::with_capacity(plan.processes.len());
        let mut slots = entries.iter();
        for (process, evaluated) in plan.processes.iter().enumerate() {
            let place = |entry: usize| {
                owners
                    .get(entry)
                    .filter(|&&(owner, _)| owner == process)
                    .map(|&(_, position)| Place {
                        row: DescriptorIndex::Circuit(position),
                        col: DescriptorIndex::NoiseInput,
                        key: (position, 0, 0),
                    })
            };
            let fixed = evaluated
                .injections
                .iter()
                .enumerate()
                .filter(|_| matches!(slots.next(), Some(None)))
                .map(|(position, injection)| {
                    (
                        DescriptorIndex::Circuit(position),
                        DescriptorIndex::NoiseInput,
                        injection.gain.re,
                    )
                })
                .collect::<Vec<_>>();
            let descriptor = match &measured {
                None => TransientNoiseTransfer::Rational(Calls::default().realize(
                    &[],
                    place,
                    &fixed,
                )?),
                Some((statics, dynamics, calls)) => {
                    match dynamics.capacitive(statics, place, &fixed) {
                        Some(descriptor) => TransientNoiseTransfer::Rational(descriptor?),
                        None => {
                            let calls = calls
                                .as_ref()
                                .expect("a linearization with states was measured per call");
                            if transient
                                && let Some(history) = calls.noise_history(
                                    statics,
                                    place,
                                    &fixed,
                                    evaluated.injections.len(),
                                )?
                            {
                                TransientNoiseTransfer::History(history)
                            } else {
                                TransientNoiseTransfer::Rational(
                                    calls.realize(statics, place, &fixed)?,
                                )
                            }
                        }
                    }
                }
            };
            realizations.push(crate::vm::NoiseProcessRealization {
                process_id: evaluated.process_id,
                descriptor,
                injections: evaluated
                    .injections
                    .iter()
                    .map(|injection| (injection.node_pos, injection.node_neg))
                    .collect(),
            });
        }
        Ok(realizations)
    }

    /// Checked noise-source evaluation path for callers that can surface
    /// runtime model diagnostics instead of panicking or dropping sources.
    #[cfg(all(
        not(feature = "native"),
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn evaluate_scalar_sources(
        &mut self,
        circuit_voltages: &[f64],
        analysis: SourceAnalysis,
    ) -> Result<Vec<EvaluatedNoiseSource>, VmError> {
        self.try_update_all_voltages(circuit_voltages)?;
        self.begin_observation(self.noise_mode);

        let context = &mut self.context;
        let model = &self.model;
        let program_active = &self.program_active;
        let legacy_noise_artifact = model.noise_process_schema == 0;

        context.clear_currents();
        context.currents.reserve(model.stamp_programs.len());
        let mut vm = Vm::new(context);
        let assignment_split = model
            .assignment_steps
            .iter()
            .position(Self::assignment_step_reads_contribution_current)
            .unwrap_or(model.assignment_steps.len());
        Self::execute_assignment_steps(
            &mut vm,
            &model.variable_names,
            &model.assignment_steps[..assignment_split],
        )?;
        Self::populate_noise_current_probe_cache(&mut vm, model, program_active)?;
        // Preserve source order while running every assignment exactly once:
        // the suffix beginning at the first contribution-current read waits
        // until the contribution vector is complete. This matches the
        // native/WASM split without double-running self-referential or
        // stateful assignments.
        Self::execute_assignment_steps(
            &mut vm,
            &model.variable_names,
            &model.assignment_steps[assignment_split..],
        )?;

        let circuit_node = |index: &StampIndex| -> usize {
            match index {
                StampIndex::Terminal(t) => self.node_mapping.get(*t).copied().unwrap_or(0),
                StampIndex::Internal(i) => self.internal_node_indices.get(*i).copied().unwrap_or(0),
                StampIndex::Branch(k) => self.branch_current_indices.get(*k).copied().unwrap_or(0),
                StampIndex::Ground => 0,
            }
        };

        let mut sources = Vec::with_capacity(model.noise_sources.len());
        for (idx, source) in model.noise_sources.iter().enumerate() {
            if !analysis.includes(source) {
                continue;
            }
            let active = if source.injections.is_empty() {
                program_active
                    .get(source.program_idx)
                    .copied()
                    .unwrap_or(true)
            } else {
                source.injections.iter().any(|injection| {
                    program_active
                        .get(injection.program_idx)
                        .copied()
                        .unwrap_or(true)
                })
            };
            if !active {
                continue;
            }
            let psd_program = &source.psd_program;
            let psd = vm.execute(psd_program)?;
            let psd = Self::noise_power(psd, &self.name, &self.negative_noise_reports, || {
                source
                    .name
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("noise{idx}"))
            })?;
            if psd == 0.0 {
                continue;
            }
            let scales_as_current = Self::noise_scales_as_current(
                model,
                source.is_current,
                source.branch_ordinal,
                source.program_idx,
            );
            let exponent = source
                .exponent_program
                .as_ref()
                .map(|p| vm.execute(p))
                .transpose()?
                .map(|value| Self::finite_result(value, || format!("noise source {idx} exponent")))
                .transpose()?;

            // Potential-contribution noise is a series EMF on the branch
            // equation row; current noise injects across the node pair
            let (node_pos, node_neg) = match (scales_as_current, source.branch_ordinal) {
                (false, Some(ordinal)) => (
                    self.branch_current_indices
                        .get(ordinal)
                        .copied()
                        .unwrap_or(0),
                    0,
                ),
                _ => (circuit_node(&source.pos), circuit_node(&source.neg)),
            };

            sources.push(EvaluatedNoiseSource {
                // Pre-grouped cache artifacts did not persist a process id,
                // so serde initializes every source to zero. Give those
                // artifacts deterministic dense identities by source index.
                process_id: if legacy_noise_artifact {
                    idx
                } else {
                    source.process_id
                },
                node_pos,
                node_neg,
                psd,
                exponent,
                table: source.table.clone(),
                name: source
                    .name
                    .as_ref()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| format!("noise{idx}")),
            });
        }
        Ok(sources)
    }

    /// Value of a differentiation axis: a unified node voltage or a
    /// branch-current unknown
    fn axis_value(context: &VmContext, axis: &crate::codegen::ColumnAxis) -> f64 {
        match axis {
            crate::codegen::ColumnAxis::Node(node) => Self::unified_node_voltage(context, *node),
            crate::codegen::ColumnAxis::Branch(k) => context
                .branch_current_values
                .get(*k)
                .copied()
                .unwrap_or(0.0),
        }
    }

    /// Voltage of a unified node index (terminals first, then internal
    /// nodes; `GROUND_NODE` is the global reference)
    fn unified_node_voltage(context: &VmContext, node: usize) -> f64 {
        let num_terminals = context.terminal_count();
        if node == crate::expr_converter::GROUND_NODE {
            0.0
        } else if node < num_terminals {
            context.voltages.get(node).copied().unwrap_or(0.0)
        } else {
            context
                .internal_voltages
                .get(node - num_terminals)
                .copied()
                .unwrap_or(0.0)
        }
    }

    /// Convert a StampIndex to circuit node
    fn index_to_node(
        index: &StampIndex,
        node_mapping: &[usize],
        internal_node_indices: &[usize],
        branch_current_indices: &[usize],
    ) -> Option<usize> {
        match index {
            StampIndex::Terminal(t) => {
                let node = node_mapping.get(*t).copied().unwrap_or(0);
                if node > 0 { Some(node - 1) } else { None }
            }
            StampIndex::Internal(i) => {
                let node = internal_node_indices.get(*i).copied().unwrap_or(0);
                if node > 0 { Some(node - 1) } else { None }
            }
            StampIndex::Branch(k) => {
                let node = branch_current_indices.get(*k).copied().unwrap_or(0);
                if node > 0 { Some(node - 1) } else { None }
            }
            StampIndex::Ground => None,
        }
    }

    /// Convert a stamp index to matrix node index for this device instance.
    pub fn stamp_index_to_node(&self, index: &StampIndex) -> Option<usize> {
        match index {
            StampIndex::Internal(i) => {
                let mapped = self.internal_node_indices.get(*i).copied().unwrap_or(0);
                if mapped > 0 {
                    Some(mapped - 1)
                } else {
                    Some(self.model.num_terminals + *i)
                }
            }
            _ => Self::index_to_node(
                index,
                &self.node_mapping,
                &self.internal_node_indices,
                &self.branch_current_indices,
            ),
        }
    }

    fn infer_current_terminal_pair(
        program: &crate::codegen::StampProgram,
    ) -> Option<(usize, usize)> {
        let mut pos_endpoint = None;
        let mut neg_endpoint = None;

        for loc in &program.stamp_locations {
            let endpoint = match loc.row {
                StampIndex::Terminal(term) => term,
                StampIndex::Ground => CURRENT_PAIR_GROUND,
                _ => continue,
            };

            if loc.sign < 0.0 {
                if pos_endpoint.replace(endpoint).is_some() {
                    return None;
                }
            } else if loc.sign > 0.0 && neg_endpoint.replace(endpoint).is_some() {
                return None;
            }
        }

        match (pos_endpoint, neg_endpoint) {
            (Some(pos), Some(neg)) if pos != neg => Some((pos, neg)),
            _ => None,
        }
    }
}

/// One noise source evaluated at an operating point
#[derive(Debug, Clone)]
pub struct EvaluatedNoiseSource {
    /// Dense syntactic process identity.
    pub process_id: usize,
    /// Positive injection circuit node (0 = ground); for potential
    /// contributions this is the branch-equation row's unknown
    pub node_pos: usize,
    /// Negative injection circuit node (0 = ground)
    pub node_neg: usize,
    /// Power spectral density at the operating point (A²/Hz for current
    /// contributions, V²/Hz for potential contributions). For table
    /// sources this is the scale applied to the interpolated value.
    pub psd: f64,
    /// Flicker frequency exponent: S(f) = psd / f^exp (None = white)
    pub exponent: Option<f64>,
    /// Frequency-interpolated PSD table: sorted (f, p) points and whether
    /// interpolation runs in log-log coordinates
    pub table: Option<(Vec<(f64, f64)>, bool)>,
    /// Source label
    pub name: String,
}

/// One complex circuit injection of a coherent noise process.
#[derive(Debug, Clone)]
pub struct EvaluatedNoiseInjection {
    pub node_pos: usize,
    pub node_neg: usize,
    pub gain: num_complex::Complex64,
}

/// One syntactic Verilog-A noise process evaluated at a frequency.
#[derive(Debug, Clone)]
pub struct EvaluatedNoiseProcess {
    pub process_id: usize,
    pub psd: f64,
    pub exponent: Option<f64>,
    pub table: Option<(Vec<(f64, f64)>, bool)>,
    pub name: String,
    pub injections: Vec<EvaluatedNoiseInjection>,
    /// What the process adds to the input of each operator whose equation a
    /// periodic analysis solves, by the operator's place in the frame (see
    /// [`VerilogADevice::try_install_periodic_noise_frame`]). The injections
    /// then hold those operators' outputs still. Empty without a frame.
    pub operator_inputs: Vec<(usize, f64)>,
}

/// How a module moves with the output of one operator of its periodic frame.
#[derive(Debug, Clone, PartialEq)]
pub struct PeriodicOutputPartials {
    /// Zero-based rows of the circuit, each with what the module adds to its
    /// residual, the currents leaving a node: a current, and a charge whose
    /// rate is one. A row can be named more than once.
    pub equations: Vec<(usize, f64, f64)>,
    /// Each operator of the frame whose input noise moves, by its place in
    /// the frame, with what the output adds to that input.
    pub inputs: Vec<(usize, f64)>,
}

/// One process's gains under a periodic frame, and what it adds to each
/// operator's input by `(site, process)`.
struct OutputGains {
    injections: Vec<EvaluatedNoiseInjection>,
    inputs: std::collections::BTreeMap<(usize, usize), f64>,
}

/// Positions of the small-signal entries. Descriptors also retain the
/// differentiated equation for each position as `(stamp program, model
/// row, sign)` or a structural entry's own index.
struct SmallSignalLayout {
    positions: Vec<(usize, usize)>,
    keys: Vec<(usize, usize, u64)>,
}

/// A module's noise processes at an operating point, before their gains:
/// each injection's gain program as `(process, injection, scale)`, or `None`
/// for a gain the process already carries, and the variables the gain runs
/// start from.
struct NoisePlan {
    processes: Vec<EvaluatedNoiseProcess>,
    gains: Vec<Option<(usize, usize, f64)>>,
    variable_seed: Vec<f64>,
}

/// Select processes before producing injections or measuring gains. This
/// also keeps AC-only operators out of transient noise realizations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceAnalysis {
    Noise,
    Ac,
}

impl SourceAnalysis {
    // Coherent parallel currents add and voltages coincide. Only independent
    // noise processes combine in power rather than in amplitude.
    fn gain_scale(self, multiplicity: f64, current: bool) -> f64 {
        match (self, current) {
            (Self::Ac, true) => multiplicity,
            (Self::Ac, false) => 1.0,
            (Self::Noise, true) => multiplicity.sqrt(),
            (Self::Noise, false) => multiplicity.sqrt().recip(),
        }
    }

    fn includes(self, source: &crate::codegen::CompiledNoiseSource) -> bool {
        source.ac_quadrature.is_some() == (self == Self::Ac)
    }
}

impl NoisePlan {
    /// The gain programs to measure, and each injection's entry among them.
    fn gain_entries(&self) -> (Vec<(usize, usize, f64)>, Vec<Option<usize>>) {
        let mut programs = Vec::new();
        let entries = self
            .gains
            .iter()
            .map(|gain| {
                gain.map(|gain| {
                    programs.push(gain);
                    programs.len() - 1
                })
            })
            .collect();
        (programs, entries)
    }
}

/// Result of Jacobian computation
#[derive(Debug, Clone)]
pub struct JacobianEntry {
    /// Computed derivative value
    pub value: f64,
    /// Row stamp index
    pub row: StampIndex,
    /// Column stamp index
    pub col: StampIndex,
    /// Index of the stamp program
    pub program_idx: usize,
    /// Index within Jacobian programs
    pub jacobian_idx: usize,
}

/// Builder for creating device instances with parameter overrides
pub struct DeviceBuilder {
    model: CompiledModel,
    name: SmolStr,
    nodes: Vec<usize>,
    params: Vec<(String, f64)>,
    temperature: f64,
    canonical_ir: Option<CanonicalIrArtifact>,
}

impl DeviceBuilder {
    /// Create a new builder
    pub fn new(model: CompiledModel, name: impl Into<SmolStr>) -> Self {
        Self {
            model,
            name: name.into(),
            nodes: Vec::new(),
            params: Vec::new(),
            temperature: 300.15, // 27°C
            canonical_ir: None,
        }
    }

    /// Set terminal connections
    pub fn nodes(mut self, nodes: &[usize]) -> Self {
        self.nodes = nodes.to_vec();
        self
    }

    /// Set a parameter
    pub fn param(mut self, name: &str, value: f64) -> Self {
        self.params.push((name.to_string(), value));
        self
    }

    /// Set temperature
    pub fn temperature(mut self, temp_k: f64) -> Self {
        self.temperature = temp_k;
        self
    }

    /// Provide the canonical artifact used by native, browser, and noise evaluation.
    pub fn canonical_ir(mut self, artifact: CanonicalIrArtifact) -> Self {
        self.canonical_ir = Some(artifact);
        self
    }

    /// Build the device
    pub fn build(self) -> VerilogADevice {
        self.try_build().unwrap_or_else(|err| {
            panic!("Verilog-A device builder failed: {err}");
        })
    }

    /// Checked build path that reports native-JIT and parameter-default
    /// failures instead of panicking.
    pub fn try_build(self) -> Result<VerilogADevice, VmError> {
        let Self {
            model,
            name,
            nodes,
            params,
            temperature,
            canonical_ir,
        } = self;

        #[cfg(feature = "native")]
        if canonical_ir.is_none() {
            return Err(VmError::NativeJit(
                "DeviceBuilder requires canonical IR when native JIT is enabled; no interpreter fallback".to_string(),
            ));
        }
        let parameters = params
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect::<Vec<_>>();
        VerilogADevice::try_new_with_environment_and_control(
            name,
            model,
            canonical_ir.as_ref(),
            &nodes,
            &parameters,
            InstanceEnvironment {
                temperature,
                ..Default::default()
            },
            &crate::NoPipelineControl,
        )
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(all(
    test,
    not(feature = "native"),
    not(all(feature = "wasm-jit", target_arch = "wasm32"))
))]
mod bytecode_assignment_integrity_tests {
    use super::VerilogADevice;
    use crate::codegen::{AssignmentProgram, AssignmentStep, BytecodeProgram, Instruction};
    use crate::vm::{Vm, VmContext, VmError};

    #[test]
    fn scalar_assignment_outside_runtime_storage_fails_closed() {
        let mut context = VmContext::default();
        context.variables = vec![7.0].into();
        let mut vm = Vm::new(&mut context);
        let steps = [AssignmentStep::Assign(AssignmentProgram {
            occurrence_source: None,
            var_index: 1,
            program: BytecodeProgram {
                instructions: vec![Instruction::PushParam(999)],
            },
        })];

        let error = VerilogADevice::execute_assignment_steps(&mut vm, &[], &steps)
            .expect_err("malformed scalar assignment targets must not disappear");
        assert!(matches!(&error, VmError::InvalidInstruction(_)));
        assert!(error.to_string().contains("assignment target variable"));
        assert_eq!(*vm.context.variables, vec![7.0]);
    }

    #[test]
    fn indexed_assignment_outside_runtime_storage_fails_closed() {
        let mut context = VmContext::default();
        context.variables = vec![7.0].into();
        let mut vm = Vm::new(&mut context);
        let steps = [AssignmentStep::AssignIndexed {
            occurrence_source: None,
            base: 1,
            len: 1,
            lower: 0,
            index: BytecodeProgram {
                instructions: vec![Instruction::PushConst(0.0)],
            },
            value: BytecodeProgram {
                instructions: vec![Instruction::PushParam(999)],
            },
        }];

        let error = VerilogADevice::execute_assignment_steps(&mut vm, &[], &steps)
            .expect_err("malformed indexed assignment targets must not disappear");
        assert!(matches!(&error, VmError::InvalidInstruction(_)));
        assert!(error.to_string().contains("indexed assignment target"));
        assert_eq!(*vm.context.variables, vec![7.0]);
    }

    #[test]
    fn compiled_assignment_layout_rejects_misplaced_initialization() {
        use rspice_veriloga_runtime::AnalogEvaluationPhase;
        let invalid_phase = [AssignmentStep::Initialization {
            phase: AnalogEvaluationPhase::Evaluation,
            body: Vec::new(),
        }];
        assert!(VerilogADevice::validate_compiled_assignment_layout(0, &invalid_phase).is_err());
        let nested = [AssignmentStep::Initialization {
            phase: AnalogEvaluationPhase::Declarations,
            body: vec![AssignmentStep::Initialization {
                phase: AnalogEvaluationPhase::Initialization,
                body: Vec::new(),
            }],
        }];
        assert!(VerilogADevice::validate_compiled_assignment_layout(0, &nested).is_err());
    }

    #[test]
    fn compiled_assignment_layout_rejects_corrupt_scalar_and_indexed_targets() {
        let scalar = [AssignmentStep::Assign(AssignmentProgram {
            occurrence_source: None,
            var_index: 1,
            program: BytecodeProgram {
                instructions: vec![Instruction::PushConst(9.0)],
            },
        })];
        let error = VerilogADevice::validate_compiled_assignment_layout(1, &scalar)
            .expect_err("out-of-range scalar target must fail model validation");
        assert!(matches!(error, VmError::InvalidModel(_)));

        let indexed = [AssignmentStep::AssignIndexed {
            occurrence_source: None,
            base: usize::MAX,
            len: 2,
            lower: 0,
            index: BytecodeProgram {
                instructions: vec![Instruction::PushConst(0.0)],
            },
            value: BytecodeProgram {
                instructions: vec![Instruction::PushConst(9.0)],
            },
        }];
        let error = VerilogADevice::validate_compiled_assignment_layout(1, &indexed)
            .expect_err("overflowing indexed target must fail model validation");
        assert!(matches!(error, VmError::InvalidModel(_)));
    }
}

#[cfg(all(
    test,
    not(feature = "native"),
    not(all(feature = "wasm-jit", target_arch = "wasm32"))
))]
mod bytecode_laplace_derivative_tests {
    use super::VerilogADevice;
    use crate::{CompilerOptions, VerilogACompiler};

    const SOURCE: &str = r#"
`include "disciplines.vams"
module laplace_derivative_device(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#;

    fn evaluate_at(voltage: f64) -> f64 {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(SOURCE).expect("compile Laplace fixture");
        let mut device =
            VerilogADevice::try_new("LAPLACE_FD", model, &[1, 0]).expect("build device");
        device.try_begin_analysis(2).expect("begin transient");
        device.set_timestep(0.5);
        device.update_voltages(&[voltage]);
        device.try_evaluate().expect("evaluate transient")[0]
    }

    #[test]
    fn transient_device_jacobian_matches_primal_finite_difference() {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(SOURCE).expect("compile Laplace fixture");
        let mut device =
            VerilogADevice::try_new("LAPLACE_JAC", model, &[1, 0]).expect("build device");
        device.try_begin_analysis(2).expect("begin transient");
        device.set_timestep(0.5);
        device.update_voltages(&[0.75]);

        let epsilon = 1.0e-6;
        let finite_difference =
            (evaluate_at(0.75 + epsilon) - evaluate_at(0.75 - epsilon)) / (2.0 * epsilon);
        let jacobian = device
            .try_compute_jacobian()
            .expect("compute transient Jacobian");

        assert!((finite_difference - 1.0 / 3.0).abs() < 1.0e-9);
        assert!(
            jacobian
                .iter()
                .any(|entry| (entry.value - finite_difference).abs() < 1.0e-9),
            "Jacobian {jacobian:?} does not contain finite-difference action {finite_difference}"
        );
    }
}

#[cfg(test)]
mod static_dae_device_tests {
    use super::VerilogADevice;
    use crate::{CompilerOptions, VerilogACompiler, vm::VerilogAEvaluationMode as Mode};

    #[test]
    fn static_dae_native_edges_preserve_trajectories_and_algebraic_paths() {
        let source = include_str!("../tests/fixtures/static_dae_edges.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "EDGES_STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0, 2],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        // Time, dt, input, held sum, direct limited-slew gain, rate direction.
        for (time, dt, voltage, held, direct, rate_direction) in [
            (0.0, 1.0, 1.0, 2.0, 1.0, 0.0),
            (1.0, 1.0, 5.0, 3.5, 0.0, 1.0),
            (1.5, 0.5, 5.0, 4.75, 0.0, 1.0),
            (2.0, 0.5, 5.0, 6.0, 0.0, 1.0),
            (3.0, 1.0, 5.0, 12.5, 0.0, 1.0),
            (4.0, 1.0, 1.0, 12.0, 0.0, -1.0),
            (4.5, 0.5, 1.0, 10.75, 0.0, -1.0),
            (5.0, 0.5, 1.0, 9.5, 0.0, -1.0),
            (6.0, 1.0, 1.0, 2.0, 1.0, 0.0),
        ] {
            device.set_time(time);
            device.set_timestep(dt);
            let mut dynamic = [0.0; 2];
            device
                .try_stamp(
                    &[voltage, 0.5],
                    |row, col, value| {
                        assert_eq!(row, 0);
                        dynamic[col] += value;
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(
                dynamic,
                [
                    4.0 + direct + if time == 0.0 { 2.0 } else { 3.0 / dt },
                    rate_direction * dt
                ]
            );
            let before = format!("{:?}", device.context);
            for (probe, rate) in [(voltage, 0.5), (voltage + 0.25, 0.25), (voltage, 0.5)] {
                let (mut jacobian, mut rhs) = ([0.0; 2], 0.0);
                device
                    .try_stamp_with_mode(
                        &[probe, rate],
                        |row, col, value| {
                            assert_eq!(row, 0);
                            jacobian[col] += value;
                        },
                        |row, value| {
                            assert_eq!(row, 0);
                            rhs += value;
                        },
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, [4.0 + direct, 0.0], "time={time} probe={probe}");
                assert_eq!(
                    jacobian[0] * probe + jacobian[1] * rate - rhs,
                    (4.0 + direct) * probe + held
                );
                assert_eq!(format!("{:?}", device.context), before);
            }
            let mut callbacks = 0;
            device
                .try_stamp_with_mode(
                    &[-1.0, 0.5],
                    |_, _, _| callbacks += 1,
                    |_, _| {},
                    Mode::StaticDaeProbe,
                )
                .expect_err("late invalid contribution");
            assert_eq!(callbacks, 0);
            assert_eq!(format!("{:?}", device.context), before);
            device.context.advance_state().unwrap();
        }
    }

    #[test]
    fn static_dae_native_delay_retains_waveform_and_control_jacobian() {
        let source = include_str!("../tests/fixtures/static_dae_delay.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "DELAY_STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0, 2],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        device.set_timestep(1.0);
        for (time, voltage) in [(0.0, 1.0), (1.0, 5.0), (2.0, 9.0)] {
            device.set_time(time);
            let mut dynamic = [0.0; 2];
            device
                .try_stamp(
                    &[voltage, 0.25],
                    |row, col, value| {
                        assert_eq!(row, 0);
                        dynamic[col] += value;
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(dynamic, if time == 0.0 { [4.0, 0.0] } else { [6.5, -4.0] });
            let before = format!("{:?}", device.context);
            for (probe, delay) in [(voltage, 0.25), (voltage + 1.0, 0.125), (voltage, 0.25)] {
                let (mut jacobian, mut rhs) = ([0.0; 2], 0.0);
                device
                    .try_stamp_with_mode(
                        &[probe, delay],
                        |row, col, value| {
                            assert_eq!(row, 0);
                            jacobian[col] += value;
                        },
                        |row, value| {
                            assert_eq!(row, 0);
                            rhs += value;
                        },
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, if time == 0.0 { [2.0, 0.0] } else { [2.0, -4.0] });
                let current = jacobian[0] * probe + jacobian[1] * delay - rhs;
                let expected = 2.0 * probe
                    + if time == 0.0 {
                        2.0
                    } else {
                        2.0 * voltage - 1.0 - 4.0 * delay
                    };
                assert_eq!(current, expected);
                assert_eq!(format!("{:?}", device.context), before);
            }
            let mut callbacks = 0;
            device
                .try_stamp_with_mode(
                    &[-1.0, 0.25],
                    |_, _, _| callbacks += 1,
                    |_, _| {},
                    Mode::StaticDaeProbe,
                )
                .expect_err("late invalid contribution");
            assert_eq!(callbacks, 0);
            assert_eq!(format!("{:?}", device.context), before);
            device.context.advance_state().unwrap();
        }
    }

    #[test]
    fn static_dae_native_zi_retains_samples_ramps_and_jacobians() {
        let source = include_str!("../tests/fixtures/static_dae_zi.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "ZI_STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0, 0],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        // y[k] = 0.5*u[k] + 0.5*y[k-1], once with immediate output and
        // once with a 0.25 s ramp. Between samples input changes are ignored.
        for (time, dt, voltage, held_sum, feedthrough) in [
            (0.0, 0.125, 2.0, 1.0, 0.5),
            (0.125, 0.125, 4.0, 1.5, 0.0),
            (0.25, 0.125, 6.0, 2.0, 0.0),
            (1.0, 0.75, 4.0, 3.5, 0.5),
        ] {
            device.set_time(time);
            device.set_timestep(dt);
            let mut dynamic_jacobian = 0.0;
            device
                .try_stamp(
                    &[voltage],
                    |_, _, value| dynamic_jacobian += value,
                    |_, _| {},
                )
                .unwrap();
            assert!(
                (dynamic_jacobian - (2.0 + if time == 0.0 { 0.0 } else { 3.0 / dt } + feedthrough))
                    .abs()
                    < 1e-12
            );
            let before = format!("{:?}", device.context);
            for probe in [voltage, voltage + 1.0, voltage] {
                let (mut jacobian, mut rhs) = (0.0, 0.0);
                device
                    .try_stamp_with_mode(
                        &[probe],
                        |_, _, value| jacobian += value,
                        |_, value| rhs += value,
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, 2.0);
                assert!(
                    (jacobian * probe - rhs - (2.0 * probe + held_sum)).abs() < 1e-12,
                    "t={time}, probe={probe}: current={}",
                    jacobian * probe - rhs
                );
                assert_eq!(format!("{:?}", device.context), before);
            }
            let mut callbacks = 0;
            device
                .try_stamp_with_mode(
                    &[-1.0],
                    |_, _, _| callbacks += 1,
                    |_, _| {},
                    Mode::StaticDaeProbe,
                )
                .expect_err("late invalid contribution");
            assert_eq!(callbacks, 0);
            assert_eq!(format!("{:?}", device.context), before);
            device.context.advance_state().unwrap();
        }
    }

    #[test]
    fn distinct_integration_rules_native_preserve_weighted_derivatives_and_full_states() {
        use crate::vm::IntegrationCoefficients as Rule;
        let source = include_str!("../tests/fixtures/distinct_integration_rules.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "DISTINCT",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        let derivative = Rule::backward_euler(0.25).unwrap();
        let trapezoidal = Rule {
            previous_derivative_scale: 1.0,
            ..derivative
        };
        // At DC the integral initial conditions are 5 and 0; the filter is 2.
        // The two transient trapezoidal points have integral pairs (6.5,1.5)
        // and (9.5,4.5), filter states 2.4 and 3.84, and ddt currents 24 and 48.
        // The final point changes only the state rule to BE and crosses a wrap.
        for (time, voltage, state_rule, current, jacobian, static_current) in [
            (0.0, 2.0, Rule::inactive(), 11.0, 3.0, 11.0),
            (0.5, 4.0, trapezoidal, 42.4, 14.7, 18.4),
            (1.0, 8.0, trapezoidal, 81.84, 14.7, 33.84),
            (
                1.5,
                16.0,
                Rule::backward_euler(0.5).unwrap(),
                148.0 + 23.68 / 3.0,
                15.0 + 1.0 / 3.0,
                52.0 + 23.68 / 3.0,
            ),
        ] {
            device.set_time(time);
            device.set_timestep(if time == 0.0 { 0.0 } else { 0.5 });
            device
                .try_set_integration_rules(
                    if time == 0.0 {
                        Rule::inactive()
                    } else {
                        derivative
                    },
                    state_rule,
                )
                .unwrap();
            let (mut actual_jacobian, mut rhs) = (0.0, 0.0);
            device
                .try_stamp(
                    &[voltage],
                    |_, _, value| actual_jacobian += value,
                    |_, value| rhs += value,
                )
                .unwrap();
            assert!(
                (actual_jacobian - jacobian).abs() < 1e-12,
                "t={time}: jacobian={actual_jacobian}, expected={jacobian}"
            );
            assert!(
                (actual_jacobian * voltage - rhs - current).abs() < 1e-11,
                "t={time}: current={}, expected={current}",
                actual_jacobian * voltage - rhs
            );
            if time != 0.0 {
                let before = format!("{:?}", device.context);
                let (mut static_jacobian, mut static_rhs) = (0.0, 0.0);
                device
                    .try_stamp_with_mode(
                        &[voltage],
                        |_, _, value| static_jacobian += value,
                        |_, value| static_rhs += value,
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(static_jacobian, 2.0);
                assert!((static_jacobian * voltage - static_rhs - static_current).abs() < 1e-11);
                assert_eq!(format!("{:?}", device.context), before);
                device.context.advance_state().unwrap();
            }
        }
    }

    #[test]
    fn static_dae_native_laplace_retains_candidate_and_direct_jacobian() {
        let source = include_str!("../tests/fixtures/static_dae_laplace.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "LAPLACE_STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0, 0],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        device.set_timestep(0.5);
        // H(s) = 2 - 1/(s+1). Its BE states are 2/3 and 16/9;
        // static I = 4*V - state, with a Jacobian of exactly four.
        for (time, voltage, state) in [(0.5, 2.0, 2.0 / 3.0), (1.0, 4.0, 16.0 / 9.0)] {
            device.set_time(time);
            let mut dynamic_jacobian = 0.0;
            device
                .try_stamp(
                    &[voltage],
                    |_, _, value| dynamic_jacobian += value,
                    |_, _| {},
                )
                .unwrap();
            assert!(
                (dynamic_jacobian - if time == 0.5 { 11.0 / 3.0 } else { 29.0 / 3.0 }).abs()
                    < 1e-12
            );
            let before = format!("{:?}", device.context);
            for probe in [voltage, voltage + 1.0, voltage] {
                let (mut jacobian, mut rhs) = (0.0, 0.0);
                device
                    .try_stamp_with_mode(
                        &[probe],
                        |_, _, value| jacobian += value,
                        |_, value| rhs += value,
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, 4.0);
                assert!((jacobian * probe - rhs - (4.0 * probe - state)).abs() < 1e-12);
                assert_eq!(format!("{:?}", device.context), before);
            }
            let mut callbacks = 0;
            device
                .try_stamp_with_mode(
                    &[-1.0],
                    |_, _, _| callbacks += 1,
                    |_, _| {},
                    Mode::StaticDaeProbe,
                )
                .expect_err("late invalid contribution must fail the observation");
            assert_eq!(callbacks, 0);
            assert_eq!(format!("{:?}", device.context), before);
            device.context.advance_state().unwrap();
        }
    }

    #[test]
    fn a_final_step_body_feeds_the_equations_only_through_a_contribution() {
        let device = |body: &str| {
            let source = format!(
                "module m(p, n);\n inout p, n;\n electrical p, n;\n real x = 1.0;\n \
                 real y = 1.0;\n real z = 1.0;\n analog begin\n  {body}\n  \
                 I(p,n) <+ x*V(p,n);\n end\nendmodule\n"
            );
            let runtime = VerilogACompiler::new(CompilerOptions::default())
                .compile_runtime(&source, None)
                .unwrap();
            VerilogADevice::try_new_with_canonical_ir(
                "M",
                runtime.model,
                &runtime.canonical_ir,
                &[1, 0],
            )
            .unwrap()
        };
        // The body writes the contribution's operand, directly or through
        // another assignment.
        assert!(device("@(final_step) x = 2.0;").final_step_feeds_equations());
        assert!(device("@(final_step(\"tran\")) x = 2.0;").final_step_feeds_equations());
        assert!(device("@(final_step) y = 2.0;\n  x = y;").final_step_feeds_equations());
        // Tasks, a variable no contribution reads, another event, or no event.
        assert!(!device("@(final_step) $strobe(\"x=%g\", x);").final_step_feeds_equations());
        assert!(
            !device("@(final_step) begin z = 2.0; $strobe(\"%g\", z); end")
                .final_step_feeds_equations()
        );
        assert!(!device("@(initial_step) x = 2.0;").final_step_feeds_equations());
        assert!(!device("x = x;").final_step_feeds_equations());

        let feeding = device("@(final_step) y = 2.0;\n  x = y;\n  z = x;");
        let slot = |name: &str| {
            feeding
                .model
                .variable_names
                .iter()
                .position(|variable| variable == name)
                .unwrap()
        };
        assert!(feeding.equations_read_variable(slot("x")));
        assert!(feeding.equations_read_variable(slot("y")));
        assert!(!feeding.equations_read_variable(slot("z")));
    }

    #[test]
    fn static_dae_observation_retains_event_bodies_without_replaying_them() {
        let source = include_str!("../tests/fixtures/static_dae_events.va");
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "EVENT_STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0, 0],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        device.set_timestep(0.5);
        // The timer, the crossing and `above` at 0.5 take effect at that
        // instant: the point solves their left limit, and only the final step
        // (10.0) and the initial step (1.0) are in its equations.
        for (time, voltage, initial, final_step, expected) in [
            (0.0, -1.0, true, false, -1.0),
            (0.5, 1.0, false, true, 13.0),
        ] {
            device.set_time(time);
            device.set_analysis_step(initial, final_step);
            device
                .try_stamp(&[voltage], |_, _, _| {}, |_, _| {})
                .unwrap();
            let before = format!("{:?}", device.context);
            for _ in 0..2 {
                let (mut jacobian, mut rhs) = (0.0, 0.0);
                device
                    .try_stamp_with_mode(
                        &[voltage],
                        |_, _, value| jacobian += value,
                        |_, value| rhs += value,
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, 2.0);
                assert_eq!(jacobian * voltage - rhs, expected);
                assert_eq!(format!("{:?}", device.context), before);
            }
            device.context.advance_state().unwrap();
        }
    }

    #[test]
    fn static_dae_probe_retains_integrals_and_isolates_success_and_failure() {
        let source = r#"
module static_history(p, n);
    inout p, n; electrical p, n;
    analog begin
        I(p, n) <+ 2.0*V(p,n) + ddt(3.0*V(p,n))
                   + idt(V(p,n), 1.0) + idtmod(V(p,n), 0.25, 1.0)
                   + analysis("tran");
        if (V(p,n) < 0.0) I(p,n) <+ sqrt(V(p,n));
    end
endmodule
"#;
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "STATIC",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_begin_analysis(2).unwrap();
        device.set_timestep(0.5);
        device.set_time(0.5);
        for (time, voltage, expected) in [(0.5, 2.0, 7.25), (1.0, 4.0, 13.25)] {
            device.set_time(time);
            device
                .try_stamp(&[voltage], |_, _, _| {}, |_, _| {})
                .unwrap();
            let before = format!("{:?}", device.context);
            for _ in 0..2 {
                let (mut jacobian, mut rhs) = (0.0, 0.0);
                device
                    .try_stamp_with_mode(
                        &[voltage],
                        |row, col, value| {
                            assert_eq!((row, col), (0, 0));
                            jacobian += value;
                        },
                        |row, value| {
                            assert_eq!(row, 0);
                            rhs += value;
                        },
                        Mode::StaticDaeProbe,
                    )
                    .unwrap();
                assert_eq!(jacobian, 2.0);
                assert_eq!(jacobian * voltage - rhs, expected);
                let current: f64 = device
                    .try_evaluate_with_mode(Mode::StaticDaeProbe)
                    .unwrap()
                    .into_iter()
                    .sum();
                assert_eq!(current, expected);
                assert_eq!(format!("{:?}", device.context), before);
            }
            let mut published = 0;
            device
                .try_stamp_with_mode(
                    &[-1.0],
                    |_, _, _| published += 1,
                    |_, _| {},
                    Mode::StaticDaeProbe,
                )
                .expect_err("invalid late static contribution must surface");
            assert_eq!(published, 0);
            assert_eq!(format!("{:?}", device.context), before);
            device.context.advance_state().unwrap();
        }
    }
}

#[cfg(test)]
mod complex_small_signal_device_tests {
    use super::VerilogADevice;
    use crate::{CompilerOptions, VerilogACompiler};

    fn device(source: &str) -> VerilogADevice {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let runtime = compiler
            .compile_runtime(source, None)
            .expect("compile complex small-signal fixture");
        #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
        let device = VerilogADevice::try_new_with_canonical_ir(
            "AC_COMPLEX",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        );
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        let device = VerilogADevice::try_new("AC_COMPLEX", runtime.model, &[1, 0]);
        device.expect("build complex small-signal fixture")
    }

    fn one_port_admittance(source: &str, voltage: f64, frequency_hz: f64) -> (f64, f64) {
        let mut device = device(source);
        device.try_begin_analysis(1).expect("begin AC analysis");
        let mut entries = Vec::new();
        device
            .try_stamp_small_signal_complex(&[voltage], frequency_hz, |row, col, re, im| {
                if row == 0 && col == 0 {
                    entries.push((re, im));
                }
            })
            .expect("stamp complex small-signal fixture");
        assert!(!entries.is_empty(), "fixture produced no one-port Jacobian");
        entries
            .into_iter()
            .fold((0.0, 0.0), |(ar, ai), (br, bi)| (ar + br, ai + bi))
    }

    #[test]
    fn device_laplace_assignment_shadow_retains_complex_phase() {
        let source = r#"
`include "disciplines.vams"
module assigned_laplace(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
        I(p, n) <+ y * y;
    end
endmodule
"#;
        let (real, imag) = one_port_admittance(source, 2.0, 1.0 / std::f64::consts::TAU);
        assert!((real - 2.0).abs() <= 1.0e-12, "{real}+j{imag}");
        assert!((imag + 2.0).abs() <= 1.0e-12, "{real}+j{imag}");
    }

    #[test]
    fn device_ddt_and_idt_use_physical_frequency_actions_once() {
        let ddt = r#"
`include "disciplines.vams"
module ddt_ac(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddt(2.0e-6 * V(p, n));
endmodule
"#;
        let idt = r#"
`include "disciplines.vams"
module idt_ac(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idt(V(p, n), 0.0);
endmodule
"#;
        let frequency = 10.0;
        let omega = std::f64::consts::TAU * frequency;
        let (ddt_real, ddt_imag) = one_port_admittance(ddt, 0.0, frequency);
        assert_eq!(ddt_real, 0.0);
        assert!((ddt_imag - omega * 2.0e-6).abs() <= 1.0e-15);
        let (idt_real, idt_imag) = one_port_admittance(idt, 0.0, frequency);
        assert_eq!(idt_real, 0.0);
        assert!((idt_imag + 1.0 / omega).abs() <= 1.0e-15);
    }

    #[test]
    fn device_zi_and_absdelay_apply_quarter_cycle_phase() {
        let zi = r#"
`include "disciplines.vams"
module zi_ac(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ zi_nd(V(p, n), '{0.0, 1.0}, '{1.0}, 1.0);
endmodule
"#;
        let delay = r#"
`include "disciplines.vams"
module delay_ac(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ absdelay(V(p, n), 0.25);
endmodule
"#;
        for (label, source, frequency_hz) in [("Zi", zi, 0.25), ("absdelay", delay, 1.0)] {
            let (real, imag) = one_port_admittance(source, 0.0, frequency_hz);
            assert!(real.abs() <= 1.0e-14, "{label}: {real}+j{imag}");
            assert!((imag + 1.0).abs() <= 1.0e-14, "{label}: {real}+j{imag}");
        }
    }

    /// Simulator-control tasks are transient statements and carry no
    /// small-signal meaning, so asking for a step bound must not move — or
    /// refuse — the frequency-domain answer.
    ///
    /// The front end lowers `$bound_step`/`$discontinuity` into assignments on
    /// hidden variables that every evaluation resets, the step bound to `+inf`.
    /// The complex replay used to execute those resets like any other
    /// assignment and fail its finiteness guard on the sentinel, which took
    /// `.ac` and `.noise` away from every module that asked for a bound
    /// anywhere in its analog block.
    #[test]
    fn small_signal_answers_are_unmoved_by_simulator_control_tasks() {
        let one_port = |control: &str| {
            format!(
                r#"
`include "disciplines.vams"
module controlled_rc(p, n);
    inout p, n;
    electrical p, n;
    analog begin{control}
        I(p, n) <+ V(p, n) / 2.0e3 + ddt(1.0e-12 * V(p, n));
    end
endmodule
"#
            )
        };
        let plain = one_port("");
        let controlled = one_port(
            "\n        $bound_step(2.0e-9);\n        \
             if (V(p, n) > 1.0)\n            $discontinuity(0);",
        );

        let frequency_hz = 1.0e6;
        let reference = one_port_admittance(&plain, 0.5, frequency_hz);
        let bounded = one_port_admittance(&controlled, 0.5, frequency_hz);
        assert_eq!(
            bounded, reference,
            "a step bound is a transient request and must leave the \
             small-signal admittance exactly where it was"
        );
    }
}

#[cfg(test)]
mod analysis_lifecycle_tests {
    use super::VerilogADevice;
    use crate::{CompilerOptions, VerilogACompiler};

    #[test]
    fn failed_parameter_finalization_restores_dependent_values_and_activation() {
        for (declaration, contribution) in [
            ("parameter real quotient=1.0/divisor;", "I(p,n)<+derived;"),
            (
                "parameter real limited=1 from [0:divisor];",
                "I(p,n)<+derived;",
            ),
            ("", "if (1.0/divisor) V(p,n)<+derived;"),
        ] {
            let source = format!(
                "module parameter_transaction(p,n); inout p,n; electrical p,n;
                parameter real base=2, divisor=1;
                parameter real derived=base*3;
                {declaration} analog begin {contribution} end endmodule"
            );
            let runtime = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let mut device = VerilogADevice::try_new_with_canonical_ir(
                "PARAMETERS",
                runtime.model,
                &runtime.canonical_ir,
                &[1, 0],
            )
            .unwrap();
            device.try_set_parameter("base", 5.0).unwrap();
            device.try_set_parameter("divisor", 0.0).unwrap();
            let previous = device.context.clone();
            let previous_programs = device.program_active.clone();
            let previous_branches = device.branch_active.clone();
            device
                .try_resolve_parameter_defaults()
                .expect_err("the final vector or activation guard is invalid");
            assert_eq!(
                device.context.parameters, previous.parameters,
                "failed finalization retained partial dependent values: {source}"
            );
            assert_eq!(device.context.param_given, previous.param_given);
            assert_eq!(*device.context.variables, *previous.variables);
            assert_eq!(
                device.context.analysis_initialized,
                previous.analysis_initialized
            );
            assert_eq!(
                device.context.numerical_evaluation_valid,
                previous.numerical_evaluation_valid
            );
            assert_eq!(device.program_active, previous_programs);
            assert_eq!(device.branch_active, previous_branches);

            // The explicit assignments remain available for correction and
            // retry, while the previous derived value stayed at six on error.
            device.try_set_parameter("divisor", 2.0).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            assert_eq!(device.context.parameters[2], 15.0);
        }
    }

    #[test]
    fn public_begin_analysis_is_failure_atomic_and_starts_with_fresh_history() {
        let source = r#"
`include "disciplines.vams"
module begin_analysis_reset(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ absdelay(V(p, n), 0.5);
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let runtime = compiler
            .compile_runtime(source, None)
            .expect("compile begin-analysis reset fixture");
        let fresh_model = runtime.model.clone();
        let mut device = {
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            {
                VerilogADevice::try_new_with_canonical_ir(
                    "BEGINRESET1",
                    runtime.model,
                    &runtime.canonical_ir,
                    &[1, 0],
                )
            }
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            {
                VerilogADevice::try_new("BEGINRESET1", runtime.model, &[1, 0])
            }
        }
        .expect("build begin-analysis reset fixture");
        device.try_begin_analysis(2).unwrap();
        device.set_time(0.0);
        device.set_timestep(0.5);
        device.update_voltages(&[1.0]);
        device.try_evaluate().expect("evaluate first delay sample");
        device
            .try_advance_state()
            .expect("commit first delay sample");
        device.set_time(1.0);
        device.set_timestep(1.0);
        device.update_voltages(&[3.0]);
        let history_dependent = device
            .try_evaluate()
            .expect("evaluate interpolated delay history");
        device
            .try_advance_state()
            .expect("commit interpolated delay history");

        let before_invalid = device
            .checkpoint_state()
            .expect("capture committed state before rejected begin");
        let error = device
            .try_begin_analysis(5)
            .expect_err("an invalid analysis code must fail closed");
        assert!(error.to_string().contains("analysis type"), "got: {error}");
        assert_eq!(
            device
                .checkpoint_state()
                .expect("capture state after rejected begin"),
            before_invalid,
            "a rejected analysis begin must not partially reset the instance"
        );

        device
            .try_begin_analysis(2)
            .expect("a valid analysis begin resets the reusable instance");
        device.set_time(0.0);
        device.set_timestep(1.0);
        device.update_voltages(&[9.0]);
        device
            .try_evaluate()
            .expect("seed the reused device's fresh delay history");
        device
            .try_advance_state()
            .expect("accept the reused device's fresh delay anchor");
        device.set_time(1.0);
        device.set_timestep(1.0);
        device.update_voltages(&[9.0]);
        let restarted = device
            .try_evaluate()
            .expect("evaluate the reused device after a fresh analysis");

        let mut fresh = {
            #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
            {
                VerilogADevice::try_new_with_canonical_ir(
                    "BEGINRESET2",
                    fresh_model,
                    &runtime.canonical_ir,
                    &[1, 0],
                )
            }
            #[cfg(not(any(
                feature = "native",
                all(feature = "wasm-jit", target_arch = "wasm32")
            )))]
            {
                VerilogADevice::try_new("BEGINRESET2", fresh_model, &[1, 0])
            }
        }
        .expect("build independent fresh-analysis reference");
        fresh.try_begin_analysis(2).unwrap();
        fresh.set_time(0.0);
        fresh.set_timestep(1.0);
        fresh.update_voltages(&[9.0]);
        fresh
            .try_evaluate()
            .expect("seed independent fresh delay history");
        fresh
            .try_advance_state()
            .expect("accept independent fresh delay anchor");
        fresh.set_time(1.0);
        fresh.set_timestep(1.0);
        fresh.update_voltages(&[9.0]);
        let expected = fresh
            .try_evaluate()
            .expect("evaluate independent fresh-analysis reference");

        let bits = |values: &[f64]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(&restarted),
            bits(&expected),
            "a same-code fresh analysis must be independent of committed delay history"
        );
        assert_ne!(
            bits(&restarted),
            bits(&history_dependent),
            "the fixture must distinguish a reset analysis from the prior trajectory"
        );
    }
}

/// A named `$limit` applied by whichever backend the build has.
///
/// Ungated on purpose. In a portable build this constructor interprets the
/// bytecode entry, which is the route that refused a named limiter outright
/// before its limiting function was carried there; in a native build it is the
/// canonical JIT image. `tests/route_parity.rs` is what requires the two to
/// produce the same trace — this is what pins the numbers.
#[cfg(test)]
mod named_limiter_tests {
    use super::VerilogADevice;
    use crate::codegen::Instruction;
    use crate::vm::VerilogAEvaluationMode as Mode;
    use crate::{CompilerOptions, VerilogACompiler};

    #[test]
    fn a_named_limiter_admits_its_bodys_candidate_per_newton_iterate() {
        let source = r#"
`include "disciplines.vams"
module named_limiter_route(p, n);
    inout p, n;
    electrical p, n;
    analog function real bounded_step;
        input proposed, previous, step;
        real proposed, previous, step;
        begin
            bounded_step = proposed > previous + step ? previous + step : proposed;
        end
    endfunction
    analog I(p, n) <+ $limit(V(p, n), bounded_step, 0.25);
endmodule
"#;
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .expect("compile the named-limiter module");
        assert!(
            runtime.model.stamp_programs.iter().any(|program| {
                let mut previous = false;
                let mut store = false;
                for instruction in &program.value_program.instructions {
                    previous |= matches!(instruction, Instruction::NamedLimiterPrevious(_));
                    store |= matches!(instruction, Instruction::NamedLimiterStore(_));
                }
                previous && store
            }),
            "a named limiter's bytecode entry carries both its previous-iterate read and its \
             candidate publish"
        );

        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "LIMITROUTE1",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        )
        .expect("build the named-limiter device");
        let stamp = |device: &mut VerilogADevice, voltage: f64, mode| {
            device
                .try_stamp_with_mode(&[voltage], |_, _, _| {}, |_, _| {}, mode)
                .expect("named limiter stamp");
            device.context.currents[0]
        };
        // The first iterate has no history, so the limiter seeds from the
        // proposal and admits it whole.
        assert_eq!(stamp(&mut device, 0.5, Mode::NewtonLimited), 0.5);
        assert!(device.limiter_converged());
        // Then a jump the body refuses: a quarter of a volt per iterate.
        for expected in [0.75, 1.0, 1.25] {
            assert_eq!(
                stamp(&mut device, 2.0, Mode::NewtonLimited),
                expected,
                "the limiting function decides the iterate, not the proposal"
            );
            assert!(!device.limiter_converged());
        }
        // A bypassed evaluation reads the proposal and leaves the history.
        let history = device.context.state_values.clone();
        assert_eq!(stamp(&mut device, 2.0, Mode::StaticProbe), 2.0);
        assert_eq!(device.context.state_values, history);
    }
}

#[cfg(test)]
mod shared_checks_tests {
    use super::{CanonicalNoisePlan, CheckedModel, VerifiedArtifact, VerilogADevice};
    use crate::canonical_ir::CanonicalIrArtifact;
    use crate::{CompilerOptions, VerilogACompiler};
    use std::sync::Arc;

    /// A design's instances of one model and artifact take the checks and the
    /// grouped-noise plan the first one made. Another artifact, even with the
    /// same content, is checked again, and a dropped one is forgotten.
    #[test]
    fn a_designs_instances_of_one_model_take_the_first_instances_checks() {
        let source = r#"
`include "disciplines.vams"
module shared_checks(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1k;
    analog begin
        I(p, n) <+ V(p, n) / r;
        I(p, n) <+ white_noise(4.0 * 1.380649e-23 * 300.0 / r, "thermal");
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = Arc::new(compiler.compile(source).expect("the model compiles"));
        let artifact = VerifiedArtifact::verify(
            compiler
                .compile_canonical_ir(source)
                .expect("the canonical IR compiles"),
        )
        .expect("the canonical IR is whole");
        assert!(CanonicalNoisePlan::required_for(&model));
        let instance = |name: &str, artifact: &VerifiedArtifact| {
            VerilogADevice::try_new_shared_with_simulation_parameters_and_control(
                name,
                Arc::clone(&model),
                Some(artifact),
                &[1, 0],
                &[],
                Default::default(),
                &crate::NoPipelineControl,
            )
            .expect("the instance constructs")
        };
        let plan = |device: &VerilogADevice| match &device.canonical_noise_plan {
            CanonicalNoisePlan::Ready(plan) => Arc::clone(plan),
            other => panic!("no grouped-noise plan: {other:?}"),
        };

        let first = instance("X1", &artifact);
        let second = instance("X2", &artifact);
        assert!(Arc::ptr_eq(&plan(&first), &plan(&second)));

        let copy = VerifiedArtifact::verify(CanonicalIrArtifact::clone(&artifact))
            .expect("the copy is whole");
        let third = instance("X3", &copy);
        assert!(!Arc::ptr_eq(&plan(&first), &plan(&third)));

        let dropped = Arc::downgrade(artifact.shared());
        drop((first, second, third, artifact, copy));
        assert!(
            CheckedModel::entries()
                .iter()
                .all(|entry| !std::ptr::eq(entry.artifact.as_ptr(), dropped.as_ptr()))
        );
    }

    #[test]
    fn shared_slot_layout_keeps_parameters_and_history_per_instance() {
        let source = r#"
`include "disciplines.vams"
module shared_states(p, n);
    inout p, n;
    electrical p, n;
    parameter real scale = 1;
    analog I(p,n) <+ scale * ddt(V(p,n));
endmodule
"#;
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let model = Arc::new(report.model);
        let artifact = VerifiedArtifact::verify(report.canonical_ir).unwrap();
        let make = |scale| {
            VerilogADevice::try_new_shared_with_simulation_parameters_and_control(
                "X",
                Arc::clone(&model),
                Some(&artifact),
                &[1, 0],
                &[("scale", scale)],
                Default::default(),
                &crate::NoPipelineControl,
            )
            .unwrap()
        };
        let mut first = make(2.0);
        assert!(!first.context.state_values.is_empty());
        let initial = first.context.state_values.clone();
        first.context.state_values[0] = 42.0;
        let second = make(3.0);
        assert!(std::ptr::eq(
            first.facts.runtime_layout(&model),
            second.facts.runtime_layout(&model)
        ));
        assert_eq!(second.context.state_values, initial);
        assert_eq!(first.context.state_values[0], 42.0);
        assert_ne!(first.context.parameters, second.context.parameters);
        #[cfg(feature = "native")]
        assert_eq!(
            second.facts.native_layout(&model),
            super::compiled_model_layout_identity(&model)
        );
    }

    /// A parameter specialization is another model, with a layout of its own.
    /// Its instances answer from facts found in it, not from those of the
    /// model it was made from.
    #[test]
    fn a_parameter_specialization_has_facts_of_its_own() {
        let source = r#"
`include "disciplines.vams"
module sized(p, n);
    inout p, n;
    electrical p, n;
    parameter integer N = 2;
    real taps[0:N-1];
    real last;
    integer k;
    analog begin
        for (k = 0; k < N; k = k + 1) taps[k] = k * V(p, n);
        last = taps[N-1];
        I(p, n) <+ 1e-3 * last;
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let parent = compiler
            .compile_runtime(source, None)
            .expect("the module compiles");
        let specialized = compiler
            .specialize_mixed_runtime_typed(
                &parent.canonical_ir,
                &[("N", crate::ScalarParameterValue::Integer(5))],
                &crate::NoPipelineControl,
            )
            .expect("the module takes the wider array");
        let instance = |report: crate::RuntimeCompileReport| {
            VerilogADevice::try_new_shared_with_simulation_parameters_and_control(
                "X1",
                Arc::new(report.model),
                Some(&VerifiedArtifact::verify(report.canonical_ir).expect("the IR is whole")),
                &[1, 0],
                &[],
                Default::default(),
                &crate::NoPipelineControl,
            )
            .expect("the instance constructs")
        };
        let slot_of_last = |device: &VerilogADevice| {
            let found = device.facts.variable_slot(&device.model, "last");
            let names = &device.model.variable_names;
            assert_eq!(found, names.iter().position(|name| name == "last"));
            found.expect("the module declares the variable")
        };

        let (parent, specialized) = (instance(parent), instance(specialized));
        assert!(!Arc::ptr_eq(&parent.facts, &specialized.facts));
        assert_ne!(slot_of_last(&parent), slot_of_last(&specialized));
    }
}

#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
mod tests {
    use super::*;
    use crate::codegen::{
        AssignmentProgram, AssignmentStep, BytecodeProgram, ColumnAxis, CompiledNoiseSource,
        JacobianEntry,
    };
    use crate::{CompilerOptions, VerilogACompiler};
    use std::sync::Arc;

    /// A negative noise power contributes no noise and warns once per source,
    /// whichever copy of the instance meets it; only a power that is not
    /// finite refuses, naming the source. -2.8e-41 is Mextram 505's `ib3_f`
    /// flicker power, which the model signs with its reverse base current.
    #[test]
    fn negative_noise_powers_read_as_zero_and_warn_once_per_source() {
        let reports = NegativeNoiseReports::default();
        let label = || "ib3_f".to_string();
        assert_eq!(
            VerilogADevice::noise_power(1e-24, "X1", &reports, label).unwrap(),
            1e-24
        );
        for negative in [-2.812432747666274e-41, -1e-20, -f64::MAX] {
            assert_eq!(
                VerilogADevice::noise_power(negative, "X1", &reports, label)
                    .unwrap()
                    .to_bits(),
                0.0_f64.to_bits(),
                "{negative:e}"
            );
        }
        for invalid in [f64::NAN, f64::NEG_INFINITY] {
            let error = VerilogADevice::noise_power(invalid, "X1", &reports, label)
                .expect_err("a power that is not finite is refused")
                .to_string();
            assert!(error.contains("'ib3_f'"), "{error}");
        }

        let reports = NegativeNoiseReports::default();
        let copy = reports.clone();
        let warning = reports
            .first("X1", "ib3_f".into(), -1e-20)
            .expect("the first negative power warns");
        assert!(
            warning.contains("'X1'") && warning.contains("'ib3_f'") && warning.contains("-1e-20"),
            "{warning}"
        );
        assert_eq!(copy.first("X1", "ib3_f".into(), -2e-20), None);
        assert!(copy.first("X1", "iex_f".into(), -1e-20).is_some());
        assert!(copy.first("X2", "ib3_f".into(), -1e-20).is_some());
    }

    /// A second engine build reuses the first build's image.
    ///
    /// The runtime model cache allocates a fresh `Arc<CompiledModel>` whenever
    /// it restores a record from disk, so an address-keyed cache reports a miss
    /// for a byte-identical model and recompiles it. Large compact models cost
    /// seconds there, so this is pinned on content identity.
    #[test]
    fn native_compilation_is_reused_across_distinct_model_allocations() {
        let source = r#"
`include "disciplines.vams"
module native_cache_identity(p, n);
  inout p, n;
  electrical p, n;
  parameter real resistance = 4.0;
  analog I(p, n) <+ V(p, n) / resistance;
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("compile cache-identity model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile cache-identity canonical IR");

        let first = Arc::new(model.clone());
        let barrier = std::sync::Barrier::new(4);
        let images = std::thread::scope(|scope| {
            let barrier = &barrier;
            let jobs: Vec<_> = (0..4)
                .map(|index| {
                    let artifact = &artifact;
                    let model = Arc::new(model.clone());
                    scope.spawn(move || {
                        barrier.wait();
                        let mut device = VerilogADevice::try_new_with_canonical_ir(
                            format!("XCACHE{index}"),
                            model,
                            artifact,
                            &[1, 0],
                        )
                        .expect("build concurrent cache-identity device");
                        device.update_voltages(&[8.0]);
                        assert_eq!(device.try_evaluate().unwrap(), vec![2.0]);
                        device.native_model
                    })
                })
                .collect();
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(images.iter().all(|image| Arc::ptr_eq(image, &images[0])));
        assert_eq!(
            native_compile_count("native_cache_identity"),
            1,
            "the first device must reach the backend exactly once"
        );

        // A separate allocation holding identical content: what a disk-cache
        // hit hands back on the next engine build.
        let second = Arc::new(model.clone());
        assert!(
            !Arc::ptr_eq(&first, &second),
            "the test must exercise two distinct allocations"
        );
        VerilogADevice::try_new_with_canonical_ir("XCACHE2", second, &artifact, &[1, 0])
            .expect("build second cache-identity device");
        assert_eq!(
            native_compile_count("native_cache_identity"),
            1,
            "an identical model must not be recompiled for a new allocation"
        );

        // Dropping every device must not invalidate the cache either: the
        // engine rebuild that motivates this cache drops the old circuit first.
        drop(first);
        VerilogADevice::try_new_with_canonical_ir("XCACHE3", Arc::new(model), &artifact, &[1, 0])
            .expect("build third cache-identity device");
        assert_eq!(
            native_compile_count("native_cache_identity"),
            1,
            "the cache must survive the last live model reference being dropped"
        );
    }

    #[test]
    fn cancellation_after_native_compilation_keeps_the_image_for_the_next_device() {
        struct CancelAfterNativeCompile;
        impl crate::PipelineControl for CancelAfterNativeCompile {
            fn is_cancelled(&self) -> bool {
                native_compile_count("native_cancelled_constructor") > 0
            }
        }
        let source = r#"
module native_cancelled_constructor(p, n);
inout p, n;
electrical p, n;
analog I(p, n) <+ V(p, n) / 4.0;
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let runtime = compiler.compile_runtime(source, None).unwrap();
        let error = VerilogADevice::try_new_with_canonical_ir_and_control(
            "cancelled",
            runtime.model.clone(),
            &runtime.canonical_ir,
            &[1, 0],
            &CancelAfterNativeCompile,
        )
        .unwrap_err();
        assert_eq!(error, VmError::CompilationCancelled);
        let mut next = VerilogADevice::try_new_with_canonical_ir(
            "next",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        assert_eq!(native_compile_count("native_cancelled_constructor"), 1);
        next.update_voltages(&[8.0]);
        assert_eq!(next.try_evaluate().unwrap(), vec![2.0]);
    }

    #[test]
    fn native_compile_cache_rejects_same_source_with_different_variable_layout() {
        let source = r#"
`include "disciplines.vams"
module native_cache_layout_identity(p, n);
  inout p, n;
  electrical p, n;
  real voltage;
  analog begin
    voltage = V(p, n);
    I(p, n) <+ voltage * voltage;
  end
endmodule
"#;
        let model = VerilogACompiler::new(CompilerOptions::default())
            .compile(source)
            .expect("compile cache-layout model");
        let mut reordered = model.clone();
        let shadow_slots = reordered
            .variable_names
            .iter()
            .enumerate()
            .filter_map(|(slot, name)| name.contains('@').then_some(slot))
            .collect::<Vec<_>>();
        assert!(
            shadow_slots.len() >= 2,
            "fixture must contain at least two derivative-shadow slots"
        );
        reordered
            .variable_names
            .swap(shadow_slots[0], shadow_slots[1]);

        let first_layout = compiled_model_layout_identity(&model);
        let reordered_layout = compiled_model_layout_identity(&reordered);
        assert_ne!(
            first_layout.0, reordered_layout.0,
            "ordered variable slots must participate in executable cache identity"
        );

        let first_key = NativeCompileCacheKey::CanonicalMir {
            role: NativeCompileRole::Evaluation,
            mir_digest: "same-mir".into(),
            source_digest: model.source_digest.clone(),
            module: model.name.clone(),
            layout: first_layout.0,
        };
        let reordered_key = NativeCompileCacheKey::CanonicalMir {
            role: NativeCompileRole::Evaluation,
            mir_digest: "same-mir".into(),
            source_digest: model.source_digest.clone(),
            module: model.name.clone(),
            layout: reordered_layout.0,
        };
        assert!(
            first_key != reordered_key,
            "a same-source cache entry must not be reused across variable-slot layouts"
        );
    }

    fn compile(source: &str) -> CompiledModel {
        VerilogACompiler::new(CompilerOptions::default())
            .compile(source)
            .expect("Verilog-A source must compile")
    }

    fn native_test_device(model: CompiledModel) -> VerilogADevice {
        let model = Arc::new(model);
        let num_terminals = model.num_terminals;
        let num_internal_nodes = model.internal_nodes;
        let num_branch_unknowns = model.branch_sources.len();
        let num_stamp_programs = model.stamp_programs.len();
        let jacobian_entry_points = model
            .stamp_programs
            .iter()
            .map(|stamp| stamp.jacobian_programs.len())
            .collect::<Vec<_>>();
        let reactive_jacobian_entry_points = model
            .stamp_programs
            .iter()
            .map(|stamp| stamp.reactive_jacobians.len())
            .collect::<Vec<_>>();

        let mut context = VmContext::with_internal_nodes(num_terminals, num_internal_nodes);
        context.port_connected = vec![1; num_terminals].into();
        for (i, param) in model.parameters.iter().enumerate() {
            context.set_param(i, param.default);
        }
        context.param_given = model
            .parameters
            .iter()
            .map(|parameter| u8::from(parameter.elaboration_given.unwrap_or(false)))
            .collect();
        context.variables.resize(model.num_variables, 0.0);
        context
            .configure_event_state_variables(&model.event_state_variables)
            .expect("native test model event-state layout configures");
        context
            .configure_evaluation_inputs(
                &model.evaluation_input_variables,
                &model.evaluation_input_derivatives,
                &model.event_state_derivatives,
            )
            .expect("native test model evaluation-input layout configures");
        context.lookup_tables = model.lookup_tables.clone().into();
        context.laplace_filters = model.laplace_filters.clone();
        context.zi_filters = model.zi_filters.clone();
        RuntimeStateLayout::of(&model)
            .allocate(&mut context, &model)
            .expect("native test model runtime state preallocates");

        // Exactly what `try_new` would decide here: this helper builds a
        // device straight from a `CompiledModel` with no canonical IR
        // artifact, so a model that needs a grouped-noise plan records that it
        // has none. The native tests below drive stamping and dispatch, never
        // noise.
        let canonical_noise_plan = if CanonicalNoisePlan::required_for(&model) {
            CanonicalNoisePlan::Unavailable(Arc::new(CanonicalNoisePlan::missing_artifact()))
        } else {
            CanonicalNoisePlan::NotRequired
        };

        let mut device = VerilogADevice {
            name: SmolStr::new("NTEST"),
            jacobian_cache: None,
            digital_event_rounds: None,
            facts: model_facts::ModelFacts::of(&model),
            delay_inputs: None,
            model,
            context,
            node_mapping: std::sync::Arc::new(vec![0; num_terminals]),
            internal_node_indices: std::sync::Arc::new(vec![0; num_internal_nodes]),
            internal_node_names: std::sync::Arc::from([]),
            num_internal_nodes,
            branch_current_indices: std::sync::Arc::new(vec![0; num_branch_unknowns]),
            program_active: vec![true; num_stamp_programs].into(),
            branch_active: vec![true; num_branch_unknowns].into(),
            branch_equation_abstols: std::sync::Arc::default(),
            integration_controls: Vec::new(),
            matrix_indices: std::sync::Arc::default(),
            #[cfg(feature = "frame-oracle")]
            frame_oracle_artifact: None,
            native_model: Arc::new(NativeModel::new_for_test_with_shape(
                num_terminals,
                num_internal_nodes,
                0,
                num_stamp_programs,
                jacobian_entry_points,
                reactive_jacobian_entry_points,
            )),
            fused_program_active: vec![1; num_stamp_programs].into(),
            canonical_noise_plan,
            noise_mode: crate::vm::VerilogAEvaluationMode::SmallSignal,
            negative_noise_reports: NegativeNoiseReports::default(),
            one_step_dae_split_safe: false,
            needs_reactive_replay: false,
            prev_discontinuity: false,
            dynamic_charge_slots: std::sync::Arc::default(),
            dynamic_charge_third_back: Vec::new(),
            dynamic_charge_rotation_scratch: Vec::new(),
            ddt_intervals: [0.0; 2],
        };
        device.resolve_dynamic_charge_slots();
        device.context.branch_current_values = vec![0.0; num_branch_unknowns];
        device.rebuild_matrix_indices();
        device
    }

    fn assert_native_hard_fail(err: VmError, feature: &str) {
        let msg = err.to_string();
        assert!(
            msg.contains("native JIT"),
            "error must identify native JIT failure, got: {msg}"
        );
        assert!(
            msg.contains(feature),
            "error must identify {feature}, got: {msg}"
        );
        assert!(
            msg.contains("no interpreter fallback"),
            "error must state the hard-fail contract, got: {msg}"
        );
    }

    fn poisoned_bytecode_program() -> BytecodeProgram {
        BytecodeProgram {
            instructions: vec![Instruction::PushParam(999)],
        }
    }

    #[cfg(not(feature = "native-bytecode-contract-tests"))]
    #[test]
    fn native_try_new_requires_canonical_ir() {
        let model = compile(
            r#"
`include "disciplines.vams"
module native_try_new_requires_canonical(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n);
endmodule
"#,
        );

        let err = VerilogADevice::try_new("N1", model, &[1, 0])
            .expect_err("normal native try_new must require canonical IR");
        assert_native_hard_fail(err, "requires canonical IR");
    }

    #[test]
    fn native_device_builder_requires_canonical_ir() {
        let model = compile(
            r#"
`include "disciplines.vams"
module builder_requires_canonical(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n);
endmodule
"#,
        );

        let err = DeviceBuilder::new(model, "B1")
            .nodes(&[1, 0])
            .try_build()
            .expect_err("native DeviceBuilder must require canonical IR");

        assert_native_hard_fail(err, "DeviceBuilder requires canonical IR");
    }

    #[test]
    fn native_device_builder_uses_canonical_ir() {
        let source = r#"
`include "disciplines.vams"
module builder_uses_canonical(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2.0;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile builder model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile builder canonical IR");

        let mut device = DeviceBuilder::new(model, "B2")
            .nodes(&[1, 0])
            .canonical_ir(artifact)
            .try_build()
            .expect("native DeviceBuilder uses canonical IR");

        assert!(device.is_using_native());
        device.update_voltages(&[4.0]);
        assert_eq!(
            device
                .try_evaluate()
                .expect("canonical builder device evaluates"),
            vec![2.0]
        );
    }

    #[test]
    fn native_device_runs_completed_current_assignments_on_all_value_paths() {
        let source = r#"
`include "disciplines.vams"
module completed_current_assignment_paths(p, n);
    inout p, n;
    electrical p, n, x;
    real sensed, reverse, port_n;
    analog begin
        I(x, n) <+ 2.0 * V(p, n);
        I(x, n) <+ 1.0;
        sensed = I(x, n);
        reverse = I(n, x);
        port_n = I(<n>);
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("compile completed-current device model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile completed-current canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("POSTCURRENT1", model, &artifact, &[1, 0])
                .expect("build completed-current native device");
        device.set_internal_node_indices(&[2, 3]);
        let solution = [2.0_f64, 0.0_f64, -5.0_f64];
        device
            .try_update_all_voltages(&solution)
            .expect("update terminal and internal voltages");

        // Readback uses the converged solver current on every value path.
        let assert_outputs = |device: &mut VerilogADevice| {
            device
                .observe_variables(&artifact)
                .expect("observation pass publishes the named variables");
            assert_eq!(device.variable("sensed"), Some(5.0));
            assert_eq!(device.variable("reverse"), Some(-5.0));
            assert_eq!(device.variable("port_n"), Some(-5.0));
        };

        assert_eq!(
            device.try_evaluate().expect("native device evaluation"),
            vec![4.0, 1.0, -5.0, -5.0]
        );
        assert_outputs(&mut device);

        device
            .try_compute_jacobian()
            .expect("native standalone Jacobian evaluation");
        assert_outputs(&mut device);

        device
            .try_stamp(&solution, |_, _, _| {}, |_, _| {})
            .expect("native fused stamp evaluation");
        assert_outputs(&mut device);

        assert!(
            device
                .try_noise_sources(&solution)
                .expect("native noise operating-point evaluation")
                .is_empty()
        );
        assert_outputs(&mut device);
    }

    /// The observation pass belongs to the CFG plan, and a module on the
    /// postfix plan must be left alone.
    ///
    /// Both halves are load-bearing. The first keeps the observation from
    /// becoming a no-op for the modules that need it — a pin that read a
    /// variable back would otherwise still pass with the whole mechanism
    /// disconnected. The second avoids replaying a postfix assignment pass
    /// that has already published every observable variable. `$limit` is also
    /// what makes this module take the postfix plan in the first place, which
    /// is why the two halves are one test.
    #[test]
    fn an_observation_serves_a_cfg_planned_module_and_leaves_a_postfix_one_alone() {
        let cfg_planned = r#"
`include "disciplines.vams"
module observation_route_cfg(p, n);
    inout p, n;
    electrical p, n;
    real scratch;
    analog begin
        scratch = V(p, n) * 3.0;
        I(p, n) <+ scratch;
    end
endmodule
"#;
        let postfix_planned = r#"
`include "disciplines.vams"
module observation_route_postfix(p, n);
    inout p, n;
    electrical p, n;
    real limited;
    analog begin
        limited = $limit(V(p, n), 0.5);
        I(p, n) <+ limited;
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());

        let model = compiler
            .compile(cfg_planned)
            .expect("compile CFG-plan model");
        let artifact = compiler
            .compile_canonical_ir(cfg_planned)
            .expect("compile CFG-plan canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("OBSCFG1", model, &artifact, &[1, 0])
                .expect("build CFG-plan native device");
        assert!(
            !device.native_model.publishes_observable_variables(),
            "a CFG-planned module's evaluation is rooted on what the CFG plan reads"
        );
        device.update_voltages(&[2.0]);
        device.try_evaluate().expect("CFG-plan evaluation");
        device
            .observe_variables(&artifact)
            .expect("observation pass runs for a CFG-planned module");
        assert_eq!(device.variable("scratch"), Some(6.0));

        let model = compiler
            .compile(postfix_planned)
            .expect("compile postfix-plan model");
        let artifact = compiler
            .compile_canonical_ir(postfix_planned)
            .expect("compile postfix-plan canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("OBSPOST1", model, &artifact, &[1, 0])
                .expect("build postfix-plan native device");
        assert!(
            device.native_model.publishes_observable_variables(),
            "a named limiter refuses the CFG lowering, so this module keeps the postfix plan"
        );
        device.update_voltages(&[10.0]);
        device.try_evaluate().expect("postfix-plan evaluation");
        let limited = device.variable("limited");
        device
            .observe_variables(&artifact)
            .expect("observation of a postfix-planned module");
        assert_eq!(
            device.variable("limited"),
            limited,
            "an observation must not advance a named limiter the evaluation owns"
        );

        let unread = postfix_planned.replace("I(p, n) <+ limited", "I(p, n) <+ V(p, n)");
        let report = compiler
            .compile_runtime(&unread, None)
            .expect("compile a limiter no equation reads");
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "OBSCFG2",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .expect("build native device");
        assert!(
            !device.native_model.publishes_observable_variables(),
            "the fixture's limiter must be one only the observation reads"
        );
        device.update_voltages(&[10.0]);
        device.try_evaluate().expect("CFG-plan evaluation");
        device
            .observe_variables(&report.canonical_ir)
            .expect("observation of a limiter no equation reads");
        assert_eq!(device.variable("limited"), Some(10.0));
    }

    /// The stepper's two reads survive a plan that publishes almost nothing.
    ///
    /// `$bound_step` and `$discontinuity` are read on `&self`, between
    /// evaluations, out of the variable array — no observation, no compile, no
    /// `&mut`. Under a CFG plan no entry reads either one, and the structured
    /// body the CFG is built from does not carry their writes at all: the front
    /// end puts those only in the flat statement stream. They stay published
    /// because [`mark_cfg_plan_variable_roots`](crate::jit::plan_builder) names
    /// them, and this is what says so on a module that is actually CFG-planned
    /// rather than one that fell back.
    ///
    /// `tests/timestep_control.rs` covers the semantics — the min of active
    /// calls, the per-evaluation reset, the rising-edge rule. What it cannot
    /// say is which plan produced them, because the routing predicate is not
    /// public. That is this test's whole subject.
    #[test]
    fn a_cfg_planned_module_still_publishes_the_simulator_control_tasks() {
        let source = r#"
`include "disciplines.vams"
module cfg_planned_simulator_control(p, n);
    inout p, n;
    electrical p, n;
    real scratch;
    analog begin
        scratch = V(p, n) * 3.0;
        $bound_step(2.0e-6);
        if (V(p, n) > 1.0)
            $discontinuity(0);
        I(p, n) <+ scratch;
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("STEPCFG1", model, &artifact, &[1, 0])
                .expect("build native device");
        assert!(
            !device.native_model.publishes_observable_variables(),
            "the fixture must take the CFG plan for this pin to mean anything"
        );

        device.context.analysis_type = 2;
        device.update_voltages(&[0.5]);
        device.try_evaluate().expect("sub-threshold evaluation");
        assert_eq!(device.try_transient_bound_step().unwrap(), Some(2.0e-6));
        assert!(!device.discontinuity_pending());

        device.update_voltages(&[1.5]);
        device.try_evaluate().expect("above-threshold evaluation");
        assert_eq!(device.try_transient_bound_step().unwrap(), Some(2.0e-6));
        assert!(device.discontinuity_pending());

        // And the procedural variable beside them is not published, which is
        // what makes the two above a root list rather than a leftover.
        assert_eq!(device.variable("scratch"), Some(0.0));
        device
            .observe_variables(&artifact)
            .expect("observation publishes the rest");
        assert_eq!(device.variable("scratch"), Some(4.5));
    }

    #[test]
    fn native_scalar_stamp_preserves_guarded_current_feedback() {
        let source = r#"
`include "disciplines.vams"
module inactive_prior_current_slot(p, n);
    inout p, n;
    electrical p, n, x;
    parameter integer enabled = 0;
    real sensed;
    analog begin
        if (enabled)
            I(x, n) <+ 10.0;
        I(x, n) <+ 0.5 * I(x, n) + 1.0;
        sensed = I(x, n);
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("compile inactive prior-current model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile inactive prior-current canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("INACTIVEPRIOR1", model, &artifact, &[1, 0])
                .expect("build inactive prior-current native device");

        device.set_internal_node_indices(&[2, 3]);
        device
            .try_stamp(&[0.0, 0.0, -2.0], |_, _, _| {}, |_, _| {})
            .expect("scalar stamp retains the inactive contribution slot");

        assert_eq!(device.context.currents, vec![0.0, 2.0, -2.0, -2.0]);
        device
            .observe_variables(&artifact)
            .expect("observation pass publishes the named variables");
        assert_eq!(device.variable("sensed"), Some(2.0));
    }

    #[test]
    fn native_stamp_paths_publish_no_solver_callbacks_after_late_runtime_failure() {
        let source = r#"
`include "disciplines.vams"
module transactional_stamp_failure(p, n);
    inout p, n;
    electrical p, n;
    integer idx;
    real values[0:0];
    analog begin
        idx = V(p, n);
        I(p, n) <+ V(p, n);
        I(p, n) <+ values[idx];
    end
endmodule
"#;
        // Each statement its own equation, as the built-in generator compiles
        // them: merged, the valid statement and the failing one would be one
        // equation, and nothing would stand before the failure.
        let compiler = VerilogACompiler::new(CompilerOptions {
            equation_per_statement: true,
            ..CompilerOptions::default()
        });
        let model = compiler
            .compile(source)
            .expect("compile transactional stamp fixture");
        assert_eq!(
            model.stamp_programs.len(),
            2,
            "fixture requires a valid contribution before the failing one"
        );
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile transactional stamp canonical IR");
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "STAMPTRANSACTION1",
            model,
            &artifact,
            &[1, 0],
        )
        .expect("build transactional native device");
        assert!(
            device.native_model.stamp_kernel_is_eligible(),
            "fixture must exercise both scalar and fused stamp paths"
        );

        let mut scalar_matrix_calls = 0usize;
        let mut scalar_rhs_calls = 0usize;
        let scalar_error = device
            .try_stamp_scalar_with_mode(
                &[2.0, 0.0],
                |_, _, _| scalar_matrix_calls += 1,
                |_, _| scalar_rhs_calls += 1,
                crate::vm::VerilogAEvaluationMode::StaticProbe,
            )
            .expect_err("late scalar contribution failure must surface");
        assert!(
            scalar_error
                .to_string()
                .contains("array index 2 outside declared bounds [0:0]"),
            "unexpected scalar stamp error: {scalar_error}"
        );
        assert_eq!(
            (scalar_matrix_calls, scalar_rhs_calls),
            (0, 0),
            "scalar stamping must publish atomically"
        );

        let mut fused_matrix_calls = 0usize;
        let mut fused_rhs_calls = 0usize;
        let fused_error = device
            .try_stamp_with_mode(
                &[2.0, 0.0],
                |_, _, _| fused_matrix_calls += 1,
                |_, _| fused_rhs_calls += 1,
                crate::vm::VerilogAEvaluationMode::StaticProbe,
            )
            .expect_err("late fused contribution failure must surface");
        assert!(
            fused_error
                .to_string()
                .contains("array index 2 outside declared bounds [0:0]"),
            "unexpected fused stamp error: {fused_error}"
        );
        assert_eq!(
            (fused_matrix_calls, fused_rhs_calls),
            (0, 0),
            "fused stamping must publish atomically"
        );
    }

    /// Both arms of the conditional replace what `v` took from `c`, yet the
    /// second contribution has an entry for `c`.
    #[test]
    fn a_fused_stamp_leaves_out_only_entries_that_are_always_zero() {
        let source = r#"
`include "disciplines.vams"
module reused_variables(p, n, c);
    inout p, n, c;
    electrical p, n, c;
    real v, i;
    analog begin
        v = V(c, n);
        i = 1.0e-3 * v;
        I(c, n) <+ i;
        if (V(p, n) > 0.0)
            v = V(p, n);
        else
            v = 2.0 * V(p, n);
        i = 1.0e-3 * v * v;
        I(p, n) <+ i + ddt(1.0e-12 * v);
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile the module");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile the module's canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("REUSED1", model, &artifact, &[1, 2, 3])
                .expect("build the device");
        assert!(device.fused_stamp_driver_is_active());
        let count = |entries: &[Vec<JacobianIndex>]| entries.iter().map(Vec::len).sum::<usize>();
        let all = count(&device.matrix_indices.jacobian);
        let stamped = device.matrix_indices.stamped.entries.len();
        assert!(stamped < all, "{stamped} of {all} entries are stamped");

        let mut assembled = |fused: bool| {
            let mut places = std::collections::BTreeMap::<(usize, usize), f64>::new();
            let mut sources = std::collections::BTreeMap::<usize, f64>::new();
            let mode = crate::vm::VerilogAEvaluationMode::StaticProbe;
            let solution = [0.7, 0.1, -0.4];
            let matrix = |row, column, value| *places.entry((row, column)).or_default() += value;
            let rhs = |row, value| *sources.entry(row).or_default() += value;
            if fused {
                device.try_stamp_with_mode(&solution, matrix, rhs, mode)
            } else {
                device.try_stamp_scalar_with_mode(&solution, matrix, rhs, mode)
            }
            .expect("stamp the device");
            places.retain(|_, value| *value != 0.0);
            (places, sources)
        };
        assert_eq!(assembled(true), assembled(false));
    }

    #[test]
    fn named_limiter_device_modes_preserve_history_and_report_convergence() {
        let source = r#"
`include "disciplines.vams"
module limiter_device_modes(p, n);
    inout p, n;
    electrical p, n;
    analog function real force_value;
        input proposed, previous, forced;
        real proposed, previous, forced;
        begin
            force_value = forced;
        end
    endfunction
    analog I(p, n) <+ $limit(V(p, n), "force_value", 0.1);
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("compile limiter device model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile limiter device canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("LIMITMODES1", model, &artifact, &[1, 0])
                .expect("build native limiter device");

        device
            .try_stamp_with_mode(
                &[0.5],
                |_, _, _| {},
                |_, _| {},
                crate::vm::VerilogAEvaluationMode::NewtonLimited,
            )
            .expect("limited Newton stamp");
        assert_eq!(device.context.currents, vec![0.1]);
        assert!(!device.limiter_converged());
        let limited_history = device.context.state_values.clone();
        let limited_initialized = device.context.state_initialized.clone();
        assert!(limited_initialized.iter().any(|initialized| *initialized));

        device
            .try_compute_jacobian()
            .expect("standalone Jacobian query after limited value pass");
        assert_eq!(device.context.state_values, limited_history);
        assert_eq!(device.context.state_initialized, limited_initialized);
        assert!(
            !device.limiter_converged(),
            "standalone Jacobian evaluation must preserve the value-pass convergence result"
        );

        device
            .try_stamp_with_mode(
                &[0.8],
                |_, _, _| {},
                |_, _| {},
                crate::vm::VerilogAEvaluationMode::StaticProbe,
            )
            .expect("static probe stamp");
        assert_eq!(device.context.currents, vec![0.8]);
        assert_eq!(device.context.state_values, limited_history);
        assert_eq!(device.context.state_initialized, limited_initialized);
        assert!(
            !device.limiter_converged(),
            "static probe must not rewrite the preceding Newton convergence result"
        );

        device
            .try_stamp_with_mode(
                &[0.9],
                |_, _, _| {},
                |_, _| {},
                crate::vm::VerilogAEvaluationMode::SmallSignal,
            )
            .expect("small-signal stamp");
        assert_eq!(device.context.currents, vec![0.9]);
        assert_eq!(device.context.state_values, limited_history);
        assert_eq!(device.context.state_initialized, limited_initialized);
        assert!(!device.limiter_converged());

        device
            .try_stamp_with_mode(
                &[0.1],
                |_, _, _| {},
                |_, _| {},
                crate::vm::VerilogAEvaluationMode::NewtonLimited,
            )
            .expect("converged limited Newton stamp");
        assert_eq!(device.context.currents, vec![0.1]);
        assert!(
            device.limiter_converged(),
            "a new limited stamp must clear active once before its value and Jacobian passes"
        );
    }

    #[cfg(feature = "native-bytecode-contract-tests")]
    #[test]
    fn native_compile_cache_prunes_dropped_models_before_fresh_compile() {
        let source = r#"
`include "disciplines.vams"
module native_cache_churn_guard(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());

        let stale_image = {
            let model = Arc::new(compiler.compile(source).expect("compile first model"));
            let mut first = VerilogADevice::try_new("CACHEOLD1", Arc::clone(&model), &[1, 0])
                .expect("first model compiles to native");
            let second = VerilogADevice::try_new("CACHEOLD2", Arc::clone(&model), &[1, 0])
                .expect("same model reuses native cache");

            assert!(
                Arc::ptr_eq(&first.native_model, &second.native_model),
                "same CompiledModel Arc should share one native image"
            );
            first.update_voltages(&[4.0]);
            let currents = first.try_evaluate().expect("cached native image evaluates");
            assert_eq!(currents, vec![2.0]);

            Arc::downgrade(&first.native_model)
        };

        let model = Arc::new(compiler.compile(source).expect("compile fresh model"));
        let mut fresh = VerilogADevice::try_new("CACHEFRESH1", Arc::clone(&model), &[1, 0])
            .expect("fresh model compiles after stale cache entry");
        assert!(fresh.is_using_native());
        assert!(
            stale_image.upgrade().is_none(),
            "fresh compile must prune native image cached only for a dropped CompiledModel"
        );

        fresh.update_voltages(&[6.0]);
        let currents = fresh
            .try_evaluate()
            .expect("fresh native image evaluates after cache churn");
        assert_eq!(currents, vec![3.0]);
    }

    #[test]
    fn preallocates_runtime_state_from_all_native_entry_surfaces() {
        let mut model = compile(
            r#"
`include "disciplines.vams"
module prealloc_reactive_noise(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0;
    analog I(p, n) <+ V(p, n) * 0.0;
endmodule
"#,
        );
        assert_eq!(model.stamp_programs.len(), 1);

        model.parameters[0].default_program = Some(BytecodeProgram {
            instructions: vec![Instruction::LimitState(8)],
        });
        model.stamp_programs[0].static_condition = Some(BytecodeProgram {
            instructions: vec![
                Instruction::AbsDelayState(6),
                Instruction::AbsDelayStateMax(9),
            ],
        });
        model.stamp_programs[0]
            .reactive_jacobians
            .push(JacobianEntry {
                row: StampIndex::Terminal(0),
                col: StampIndex::Terminal(0),
                col_axis: ColumnAxis::Node(0),
                sign: 1.0,
                program: BytecodeProgram {
                    instructions: vec![
                        Instruction::DdtState(3),
                        Instruction::AbsDelayState(2),
                        Instruction::AbsDelayStateDerivative(10),
                        Instruction::TransitionState(1),
                    ],
                },
            });
        model.noise_sources.push(CompiledNoiseSource {
            process_id: 0,
            ac_quadrature: None,
            pos: StampIndex::Terminal(0),
            neg: StampIndex::Ground,
            is_current: true,
            branch_ordinal: None,
            program_idx: 0,
            psd_program: BytecodeProgram {
                instructions: vec![
                    Instruction::IdtState(5),
                    Instruction::SlewState(4),
                    Instruction::AbsDelayStateDerivativeMax(11),
                ],
            },
            exponent_program: Some(BytecodeProgram {
                instructions: vec![
                    Instruction::LimitState(6),
                    Instruction::CrossState(5),
                    Instruction::AboveState(7),
                    Instruction::LastCrossingState(8),
                ],
            }),
            table: None,
            name: None,
            injections: Vec::new(),
        });

        model.stamp_programs[0].value_program.instructions.extend([
            Instruction::IdtModState(4),
            Instruction::IdtModDerivativeState(4),
            Instruction::IdtModState(1),
        ]);
        let layout = RuntimeStateLayout::of(&model);
        assert_eq!(layout.idtmod_slots.as_ref(), &[1, 4]);
        let mut context = VmContext::with_internal_nodes(model.num_terminals, model.internal_nodes);
        layout
            .allocate(&mut context, &model)
            .expect("stateful test model runtime state preallocates");

        assert_eq!(context.idtmod_origins.len(), 2);
        context.idtmod_origins.clear();
        let mut another = VmContext::with_internal_nodes(model.num_terminals, model.internal_nodes);
        layout.allocate(&mut another, &model).unwrap();
        assert_eq!(another.idtmod_origins.len(), 2);
        assert!(context.idtmod_origins.is_empty());
        assert_eq!(context.state_values.len(), 9);
        assert_eq!(context.state_values_prev.len(), 9);
        assert_eq!(context.state_initialized.len(), 9);
        assert_eq!(context.delay_buffers.len(), 12);
        assert_eq!(context.transition_filters.len(), 2);
        assert_eq!(context.slew_filters.len(), 5);
        assert_eq!(context.cross_detectors.len(), 9);
    }

    #[test]
    fn native_runtime_preallocation_rejects_state_slot_count_overflow() {
        let mut model = compile(
            r#"
`include "disciplines.vams"
module native_state_slot_overflow(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n);
endmodule
"#,
        );
        model.stamp_programs[0]
            .value_program
            .instructions
            .push(Instruction::TransitionState(usize::MAX));

        let mut context = VmContext::with_internal_nodes(model.num_terminals, model.internal_nodes);
        let err = RuntimeStateLayout::of(&model)
            .allocate(&mut context, &model)
            .expect_err("overflowing runtime state slot must hard-fail");

        assert_native_hard_fail(err, "transition-filter runtime state slot");
    }

    #[cfg(feature = "native-bytecode-contract-tests")]
    #[test]
    fn native_runtime_helper_error_reaches_device_as_native_jit_error() {
        let model = compile(
            r#"
`include "disciplines.vams"
module native_laplace_error_path(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#,
        );

        let mut device = VerilogADevice::try_new("LERR1", model, &[1, 0])
            .expect("laplace model uses native JIT");
        device.update_voltages(&[1.0]);
        assert_eq!(
            device.context.laplace_filters.len(),
            1,
            "fixture must allocate one Laplace filter"
        );
        device.context.laplace_filters.clear();

        let err = device
            .try_evaluate()
            .expect_err("native helper metadata error must hard-fail");

        assert_native_hard_fail(err, "Laplace");
    }

    #[test]
    fn native_state_storage_preflights_before_dispatch() {
        let source = r#"
`include "disciplines.vams"
module state_storage_preflight(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddt(V(p, n));
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile state model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile state canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("STATEPRE1", model, &artifact, &[1, 0])
                .expect("state model uses native JIT");
        assert_eq!(
            device.context.state_values.len(),
            1,
            "fixture must allocate one state slot"
        );

        device.context.state_values.clear();
        let err = device
            .try_evaluate()
            .expect_err("missing state storage must preflight before native dispatch");

        assert_native_hard_fail(err, "state-value storage");
    }

    #[test]
    fn native_integration_history_storage_preflights_before_dispatch() {
        fn populated_context() -> VmContext {
            let mut context = VmContext::default();
            context.state_values.resize(1, 0.0);
            context.state_values_prev.resize(1, 0.0);
            context.state_values_older.resize(1, 0.0);
            context.state_derivatives.resize(1, 0.0);
            context.state_derivatives_prev.resize(1, 0.0);
            context.state_initialized.resize(1, false);
            context.state_candidate_valid.resize(1, 0);
            context
        }

        let required = NativeRequiredStorage {
            state_values: 1,
            state_values_prev: 1,
            state_initialized: 1,
            state_candidate_valid: 1,
            ..NativeRequiredStorage::default()
        };

        let mut context = populated_context();
        context.state_values_older.clear();
        let error = VerilogADevice::validate_native_runtime_storage(&context, required)
            .expect_err("missing older state storage must hard-fail before dispatch");
        assert_native_hard_fail(error, "older state-value storage");

        let mut context = populated_context();
        context.state_derivatives.clear();
        let error = VerilogADevice::validate_native_runtime_storage(&context, required)
            .expect_err("missing candidate derivative storage must hard-fail before dispatch");
        assert_native_hard_fail(error, "candidate state-derivative storage");

        let mut context = populated_context();
        context.state_derivatives_prev.clear();
        let error = VerilogADevice::validate_native_runtime_storage(&context, required)
            .expect_err("missing prior derivative storage must hard-fail before dispatch");
        assert_native_hard_fail(error, "prior state-derivative storage");

        let mut context = populated_context();
        context.state_candidate_valid.clear();
        let error = VerilogADevice::validate_native_runtime_storage(&context, required)
            .expect_err("missing integration candidate storage must hard-fail before dispatch");
        assert_native_hard_fail(error, "integration candidate-valid storage");
    }

    #[test]
    fn native_transition_storage_preflights_before_dispatch() {
        let source = r#"
`include "disciplines.vams"
module transition_storage_preflight(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ transition(V(p, n), 0.0, 1.0e-9, 1.0e-9);
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile transition model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile transition canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("TRANPRE1", model, &artifact, &[1, 0])
                .expect("transition model uses native JIT");
        assert_eq!(
            device.context.transition_filters.len(),
            1,
            "fixture must allocate one transition filter"
        );

        device.context.transition_filters.clear();
        let err = device
            .try_evaluate()
            .expect_err("missing transition filter storage must preflight before native dispatch");

        assert_native_hard_fail(err, "transition filter storage");
    }

    #[test]
    fn native_current_pair_preflight_errors_use_hard_fail_contract() {
        let context = VmContext::with_internal_nodes(0, 0);
        let err = VerilogADevice::validate_native_current_pairs(&context, 0, &[0])
            .expect_err("missing terminal-pair storage must hard-fail in native mode");

        assert_native_hard_fail(err, "terminal-pair current slot 0");
    }

    #[test]
    fn native_current_pair_preflight_rejects_terminal_count_mismatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let err = VerilogADevice::validate_native_current_pairs(&context, 1, &[0])
            .expect_err("terminal-pair preflight must use the compiled terminal shape");

        assert_native_hard_fail(err, "terminal context");
    }

    #[test]
    fn native_voltage_storage_rejects_terminal_count_mismatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let err = VerilogADevice::validate_native_voltage_storage(&context, 1, 0)
            .expect_err("native dispatch must reject stale terminal context shapes");

        assert_native_hard_fail(err, "terminal context");
    }

    #[test]
    fn native_parameter_storage_preflights_before_dispatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let err = VerilogADevice::validate_native_parameter_storage(&context, 1)
            .expect_err("missing parameter storage must hard-fail in native mode");

        assert_native_hard_fail(err, "parameter storage");
    }

    #[test]
    fn native_param_given_storage_preflights_before_dispatch() {
        let mut context = VmContext::with_internal_nodes(2, 0);
        context.parameters = vec![1.0].into();
        let err = VerilogADevice::validate_native_parameter_storage(&context, 1)
            .expect_err("missing parameter-given storage must hard-fail in native mode");

        assert_native_hard_fail(err, "parameter-given storage");
    }

    #[test]
    fn native_variable_storage_preflights_before_dispatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let err = VerilogADevice::validate_native_variable_storage(&context, 1)
            .expect_err("missing variable storage must hard-fail in native mode");

        assert_native_hard_fail(err, "variable storage");
    }

    #[test]
    fn native_terminal_voltage_storage_preflights_before_dispatch() {
        let context = VmContext::with_internal_nodes(1, 0);
        let err = VerilogADevice::validate_native_voltage_storage(&context, 2, 0)
            .expect_err("missing terminal-voltage storage must hard-fail in native mode");

        assert_native_hard_fail(err, "voltage storage");
    }

    #[test]
    fn native_internal_voltage_storage_preflights_before_dispatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let err = VerilogADevice::validate_native_voltage_storage(&context, 2, 1)
            .expect_err("missing internal-voltage storage must hard-fail in native mode");

        assert_native_hard_fail(err, "internal-voltage storage");
    }

    #[test]
    fn native_port_connected_storage_preflights_before_dispatch() {
        let mut context = VmContext::with_internal_nodes(2, 0);
        context.port_connected.clear();
        let err = VerilogADevice::validate_native_voltage_storage(&context, 2, 0)
            .expect_err("missing port-connected storage must hard-fail in native mode");

        assert_native_hard_fail(err, "port-connected storage");
    }

    #[test]
    fn native_laplace_storage_preflights_before_dispatch() {
        let context = VmContext::with_internal_nodes(2, 0);
        let required = NativeRequiredStorage {
            laplace_filters: 1,
            ..NativeRequiredStorage::default()
        };
        let err = VerilogADevice::validate_native_runtime_storage(&context, required)
            .expect_err("missing Laplace storage must hard-fail in native mode");

        assert_native_hard_fail(err, "Laplace filter storage");
    }

    #[test]
    fn native_branch_unknown_preflight_errors_use_hard_fail_contract() {
        let context = VmContext::with_internal_nodes(0, 0);
        let err = VerilogADevice::validate_native_branch_unknowns(&context, &[0])
            .expect_err("missing branch-current storage must hard-fail in native mode");

        assert_native_hard_fail(err, "branch-current unknown 0");
    }

    #[test]
    fn native_assignment_branch_unknown_preflights_before_dispatch() {
        let source = r#"
`include "disciplines.vams"
module assignment_branch_unknown_preflight(p, n);
    inout p, n;
    electrical p, n;
    real sensed;
    analog begin
        sensed = I(p, n);
        V(p, n) <+ sensed;
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile assignment model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile assignment canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("ABRANCH1", model, &artifact, &[1, 0])
                .expect("assignment branch-current model uses native JIT");
        assert_eq!(
            device.context.branch_current_values.len(),
            1,
            "fixture must allocate one branch-current unknown"
        );

        device.context.branch_current_values.clear();
        let err = device
            .try_evaluate()
            .expect_err("assignment branch-current load must preflight before native dispatch");

        assert_native_hard_fail(err, "branch-current unknown 0");
    }

    #[test]
    fn native_missing_entries_hard_fail_before_dependency_tables() {
        for (entry, stamps, expected) in [
            (
                NativeValueEntry::NoiseExponent(0),
                0,
                "noise exponent entry",
            ),
            (
                NativeValueEntry::StaticCondition(0),
                0,
                "static-condition entry",
            ),
            (NativeValueEntry::StampValue(0), 0, "stamp-value entry 0"),
            (
                NativeValueEntry::Jacobian { stamp: 0, entry: 0 },
                1,
                "Jacobian entry 0.0",
            ),
            (
                NativeValueEntry::ReactiveJacobian { stamp: 0, entry: 0 },
                1,
                "reactive-Jacobian entry 0.0",
            ),
            (NativeValueEntry::NoisePsd(0), 0, "noise PSD entry"),
        ] {
            let native = NativeModel::new_for_test(0, stamps, vec![0; stamps], vec![0; stamps]);
            let mut context = VmContext::with_internal_nodes(0, 0);
            let mut vm = Vm::new(&mut context);
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushConst(1.0)],
            };

            let err = VerilogADevice::run_value_program(&mut vm, &program, &native, entry)
                .expect_err("a missing native entry must not index dependencies");

            assert_native_hard_fail(err, expected);
        }
    }

    #[test]
    fn native_missing_parameter_default_entry_hard_fails_without_bytecode_execution() {
        let model = compile(
            r#"
`include "disciplines.vams"
module dependent_default(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 2.0;
    parameter real derived = base * 3.0;
    analog I(p, n) <+ V(p, n) * derived;
endmodule
"#,
        );
        assert!(
            model
                .parameters
                .iter()
                .any(|param| param.default_program.is_some()),
            "fixture must contain a dependent parameter default program"
        );

        let mut device = native_test_device(model);
        let err = device
            .try_resolve_parameter_defaults()
            .expect_err("native mode must not execute dependent default bytecode fallback");

        assert_native_hard_fail(err, "missing parameter-default entry");
    }

    #[test]
    fn native_evaluate_and_jacobian_use_native_entries_without_bytecode_execution() {
        let mut model = compile(
            r#"
`include "disciplines.vams"
module poison_value_paths(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) * 2.0;
endmodule
"#,
        );
        assert_eq!(model.stamp_programs.len(), 1);
        assert!(
            !model.stamp_programs[0].jacobian_programs.is_empty(),
            "fixture must contain Jacobian bytecode"
        );

        model.stamp_programs[0].value_program = poisoned_bytecode_program();
        for jacobian in &mut model.stamp_programs[0].jacobian_programs {
            jacobian.program = poisoned_bytecode_program();
        }

        let mut device = native_test_device(model);

        let currents = device
            .try_evaluate()
            .expect("native evaluation must ignore poisoned stamp bytecode");
        assert_eq!(currents, vec![1.0]);

        let jacobians = device
            .try_compute_jacobian()
            .expect("native Jacobian evaluation must ignore poisoned bytecode");
        assert!(
            !jacobians.is_empty(),
            "fixture should still expose native Jacobian entries"
        );
        assert!(
            jacobians
                .iter()
                .all(|entry| entry.value.abs().to_bits() == 2.0_f64.to_bits()),
            "native test Jacobian stubs should supply magnitude 2.0, got {jacobians:?}"
        );
    }

    #[test]
    fn native_static_condition_refresh_uses_native_entries_without_bytecode_execution() {
        let mut model = compile(
            r#"
`include "disciplines.vams"
module static_condition(p, n);
    inout p, n;
    electrical p, n;
    parameter real enabled = 1.0;
    real guard;
    analog begin
        guard = enabled;
        if (guard)
            I(p, n) <+ V(p, n) * 1.0e-3;
    end
endmodule
"#,
        );
        assert!(
            model
                .stamp_programs
                .iter()
                .any(|program| program.static_condition.is_some()),
            "fixture must contain a static condition program"
        );
        assert!(
            !model.assignment_steps.is_empty(),
            "fixture must contain assignment bytecode"
        );
        model.assignment_steps = vec![AssignmentStep::Assign(AssignmentProgram {
            occurrence_source: None,
            var_index: 0,
            program: BytecodeProgram {
                instructions: vec![Instruction::PushParam(999)],
            },
        })];
        for program in &mut model.stamp_programs {
            if program.static_condition.is_some() {
                program.static_condition = Some(BytecodeProgram {
                    instructions: vec![Instruction::PushParam(999)],
                });
            }
        }

        let mut device = native_test_device(model);
        device
            .try_resolve_parameter_defaults()
            .expect("native mode must refresh static conditions without bytecode fallback");

        assert!(device.program_active.iter().all(|active| *active));
    }

    #[test]
    fn native_analysis_static_condition_refreshes_when_analysis_type_changes() {
        let source = r#"
`include "disciplines.vams"
module analysis_static_condition(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if (analysis("static"))
            I(p, n) <+ V(p, n);
    end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("compile analysis static-condition model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile analysis static-condition canonical IR");
        assert!(
            model
                .stamp_programs
                .iter()
                .any(|program| program.static_condition.is_some()),
            "analysis(\"static\") guard should be peeled into a topology guard"
        );

        let mut device =
            VerilogADevice::try_new_with_canonical_ir("ANSTATIC1", model, &artifact, &[1, 0])
                .expect("analysis static condition compiles natively");

        assert!(
            device.program_active.iter().all(|active| *active),
            "default DC analysis should activate analysis(\"static\") guarded stamps"
        );

        device
            .try_set_analysis_type(2)
            .expect("transient analysis change refreshes native static conditions");
        assert!(
            device.program_active.iter().all(|active| !*active),
            "transient analysis should deactivate analysis(\"static\") guarded stamps"
        );

        device
            .try_set_analysis_type(4)
            .expect("IC analysis change refreshes native static conditions");
        assert!(
            device.program_active.iter().all(|active| *active),
            "IC analysis should reactivate analysis(\"static\") guarded stamps"
        );
    }

    #[test]
    fn native_static_refresh_without_conditions_does_not_execute_assignment_bytecode() {
        let mut model = compile(
            r#"
`include "disciplines.vams"
module unconditional_vsource(p, n);
    inout p, n;
    electrical p, n;
    real value;
    analog begin
        value = 1.0;
        V(p, n) <+ value;
    end
endmodule
"#,
        );
        assert!(
            !model.assignment_steps.is_empty(),
            "fixture must contain assignment bytecode"
        );
        assert!(
            !model.branch_sources.is_empty(),
            "fixture must contain a branch-current unknown"
        );
        assert!(
            model
                .stamp_programs
                .iter()
                .all(|program| program.static_condition.is_none()),
            "fixture must not contain static condition programs"
        );
        model.assignment_steps = vec![AssignmentStep::Assign(AssignmentProgram {
            occurrence_source: None,
            var_index: 0,
            program: BytecodeProgram {
                instructions: vec![Instruction::PushParam(999)],
            },
        })];

        let mut device = native_test_device(model);
        device
            .try_refresh_static_conditions()
            .expect("models without static conditions require no assignment evaluation");

        assert!(device.program_active.iter().all(|active| *active));
        assert!(device.branch_active.iter().all(|active| *active));
    }
}
