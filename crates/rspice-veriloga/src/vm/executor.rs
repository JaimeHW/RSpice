//! The stack machine that executes compiled bytecode programs.
//!
//! [`super::Vm`] walks a [`BytecodeProgram`] against a
//! [`super::VmContext`], pushing and popping f64 operands. Analog
//! operators appear as single instructions that consult or update the
//! context's state slots, so the executor itself holds no memory between
//! programs — all of it lives in the context.
//!
//! This is the reference runtime: whatever the JIT and the generated Rust
//! backend produce is expected to agree with it numerically.

use super::context::{
    INTEGRATION_CANDIDATE_FAILED, INTEGRATION_CANDIDATE_IDLE, INTEGRATION_CANDIDATE_NONE,
    INTEGRATION_CANDIDATE_VALID,
};
use super::{DerivativeColumn, PeriodicOperatorKind, VmContext, VmError};
use crate::array_index::{ArrayIndexError, checked_array_slot, saturated_array_upper};
use crate::codegen::{BytecodeProgram, Instruction};
use crate::integer_runtime::{IntegerBinaryOperation, integer_binary, real_to_integer};
use crate::small_signal::Cut;
use crate::timing_contract::{NormalizedSlewRates, normalize_slew_rates};
use rspice_veriloga_runtime::PortableMath as _;
use rspice_veriloga_runtime::transport_delay::DelayAction;

/// Convert an event-control operand to the Verilog-AMS `integer` it must be.
///
/// The two ways this fails are not the same kind of failure and the producer
/// is the only place that can tell them apart. A NaN or an infinity is what an
/// overshooting iterate produced and the next one may not; a finite value that
/// is not an integer, or one that rounds outside the signed 32-bit range, is
/// what the module's arithmetic computes at every point.
fn event_integer_operand(name: &str, value: f64) -> Result<i32, VmError> {
    let converted = real_to_integer(value).map_err(|error| {
        VmError::classified(
            error.is_non_finite_operand(),
            format!("{name} integer conversion failed: {error}"),
        )
    })?;
    if f64::from(converted) != value {
        return Err(VmError::InvalidRuntimeOperation(format!(
            "{name} must evaluate to an integer, got {value}"
        )));
    }
    Ok(converted)
}

/// Stack-based virtual machine for bytecode execution.
pub struct Vm<'a> {
    /// Execution context
    pub context: &'a mut VmContext,
    /// Evaluation stack
    pub stack: Vec<f64>,
    /// The locals a program's [`Instruction::StoreLocal`] writes, each
    /// written before the same program reads it.
    pub locals: Vec<f64>,
}

/// Shared native/VM/Wasm observation of a Zi site. A not-yet-frozen
/// definition is validated in temporary storage, never installed by a probe.
pub(crate) fn observe_zi_state(
    filter: &crate::zfilter::ZiFilter,
    layout: crate::codegen::ZiRuntimeLayout,
    operands: &[f64],
    time: f64,
    derivative: bool,
) -> Result<f64, VmError> {
    let count = layout.validate_operand_budget().map_err(|error| {
        VmError::InvalidRuntimeOperation(format!("Zi runtime layout rejected: {error}"))
    })?;
    if operands.len() != count {
        return Err(VmError::InvalidInstruction(
            "invalid zi observation operand count",
        ));
    }
    let definition;
    let filter = if filter.definition_is_frozen() {
        filter
    } else {
        definition = filter
            .frozen_definition(layout, operands)
            .map_err(|error| {
                VmError::classified(
                    error.is_iterate_dependent(),
                    format!(
                        "zi filter {} observation definition failed: {error}",
                        layout.filter_id
                    ),
                )
            })?;
        &definition
    };
    let output = filter
        .static_dae_output(
            operands[count - 2],
            time,
            operands[count - 1],
            layout.direct_assignment,
        )
        .map_err(|error| {
            VmError::classified(
                error.is_iterate_dependent(),
                format!(
                    "zi filter {} static observation failed: {error}",
                    layout.filter_id
                ),
            )
        })?;
    Ok(if derivative { 0.0 } else { output })
}

/// Evaluate a Zi value directly from its canonical operand slice. Browser-WASM
/// helpers use this entry rather than copying a variable-length definition into
/// the VM's heap-backed stack.
pub(crate) fn execute_zi_state(
    context: &mut VmContext,
    layout: crate::codegen::ZiRuntimeLayout,
    operands: &[f64],
) -> Result<f64, VmError> {
    let operand_count = layout.validate_operand_budget().map_err(|error| {
        VmError::InvalidRuntimeOperation(format!("Zi runtime layout rejected: {error}"))
    })?;
    if operands.len() != operand_count {
        return Err(VmError::InvalidInstruction("invalid zi operand count"));
    }
    let input = operands[operands.len() - 2];
    let transition = operands[operands.len() - 1];
    let filter_id = layout.filter_id;
    if let Some(frame) = context.periodic_frame.as_deref_mut()
        && let Some(site) = frame.site(PeriodicOperatorKind::Sampled, filter_id)
    {
        return Ok(frame.primal(site, input, None, None));
    }
    let observe = !context.evaluation_mode.dynamic_operators_enabled() || context.samples_landing();
    let filter = context
        .zi_filters
        .get_mut(filter_id)
        .ok_or(VmError::InvalidInstruction("missing zi filter"))?;
    if observe {
        return observe_zi_state(filter, layout, operands, context.time, false);
    }
    if !filter.definition_is_frozen() {
        *filter = filter
            .frozen_definition(layout, operands)
            .map_err(|error| {
                VmError::classified(
                    error.is_iterate_dependent(),
                    format!("zi filter {filter_id} definition freeze failed: {error}"),
                )
            })?;
    }
    let time = context.time;
    let transient = context.analysis_type == 2;
    context
        .zi_filters
        .get_mut(filter_id)
        .ok_or(VmError::InvalidInstruction("missing zi filter"))?
        .eval_with_transition_constraint(
            input,
            time,
            transient,
            transition,
            layout.direct_assignment,
        )
        .map_err(|error| {
            VmError::classified(
                error.is_iterate_dependent(),
                format!("zi filter {filter_id}: {error}"),
            )
        })
}

/// Read-only Zi derivative counterpart to [`execute_zi_state`].
pub(crate) fn execute_zi_state_derivative(
    context: &mut VmContext,
    layout: crate::codegen::ZiRuntimeLayout,
    operands: &[f64],
) -> Result<f64, VmError> {
    let operand_count = layout.validate_operand_budget().map_err(|error| {
        VmError::InvalidRuntimeOperation(format!("Zi runtime layout rejected: {error}"))
    })?;
    if operands.len() != operand_count {
        return Err(VmError::InvalidInstruction(
            "invalid zi derivative operand count",
        ));
    }
    let derivative = operands[operands.len() - 2];
    let transition = operands[operands.len() - 1];
    let filter_id = layout.filter_id;
    // The frame supplies the output, which nothing here moves.
    if context.small_signal_tape.is_none()
        && let Some(frame) = context.periodic_frame.as_deref()
        && frame
            .site(PeriodicOperatorKind::Sampled, filter_id)
            .is_some()
    {
        return Ok(0.0);
    }
    let observe = !context.evaluation_mode.dynamic_operators_enabled() || context.samples_landing();
    let filter = context
        .zi_filters
        .get_mut(filter_id)
        .ok_or(VmError::InvalidInstruction("missing zi filter"))?;
    if observe && context.small_signal_tape.is_none() {
        return observe_zi_state(filter, layout, operands, context.time, true);
    }
    if !filter.definition_is_frozen() {
        *filter = filter
            .frozen_definition(layout, operands)
            .map_err(|error| {
                VmError::classified(
                    error.is_iterate_dependent(),
                    format!("zi filter {filter_id} definition freeze failed: {error}"),
                )
            })?;
    }
    if let Some(tape) = context.small_signal_tape.as_deref_mut()
        && !tape.capturing_readbacks()
    {
        return Ok(tape.zi_cut(filter_id, derivative, transition, layout.direct_assignment));
    }
    let time = context.time;
    let transient = context.analysis_type == 2;
    context
        .zi_filters
        .get(filter_id)
        .ok_or(VmError::InvalidInstruction("missing zi filter"))?
        .eval_derivative_with_constraint(
            derivative,
            time,
            transient,
            transition,
            layout.direct_assignment,
        )
        .map_err(|error| {
            VmError::classified(
                error.is_iterate_dependent(),
                format!("zi filter {filter_id}: {error}"),
            )
        })
}

impl<'a> Vm<'a> {
    /// Whether the derivative running is along a noise process and of an
    /// operator whose equation the periodic analysis solves. A noise gain
    /// stops there: what the process adds to the operator's input drives that
    /// equation, so no small-signal tape cuts it.
    fn frames_noise(&self, kind: PeriodicOperatorKind, slot: usize) -> bool {
        matches!(self.context.derivative_column, DerivativeColumn::Noise(_))
            && self
                .context
                .periodic_frame
                .as_deref()
                .is_some_and(|frame| frame.solved_site(kind, slot).is_some())
    }

    #[cfg(any(
        feature = "native",
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub(crate) fn execute_analog_task<S>(
        &mut self,
        task: &crate::analog_tasks::AnalogTaskCall<BytecodeProgram, S>,
    ) -> Result<(), VmError> {
        rspice_veriloga_runtime::vm_census!("Verilog-A bytecode VM: analog task");
        let result = self.execute_analog_task_checked(task);
        if result.is_err() {
            self.context.invalidate_task_candidate();
        }
        result
    }

    #[cfg(any(
        feature = "native",
        not(all(feature = "wasm-jit", target_arch = "wasm32"))
    ))]
    fn execute_analog_task_checked<S>(
        &mut self,
        task: &crate::analog_tasks::AnalogTaskCall<BytecodeProgram, S>,
    ) -> Result<(), VmError> {
        use crate::analog_tasks::AnalogTaskKind;
        if !self.context.record_task_effects {
            return Ok(());
        }
        if let Some(guard) = &task.guard {
            let guard = self.execute(guard)?;
            if !guard.is_finite() {
                return Err(VmError::AnalogTask("task guard is not finite".into()));
            }
            if guard == 0.0 {
                return Ok(());
            }
        }
        if let Some(programs) = task.output_operands() {
            let mut values = Vec::with_capacity(programs.len());
            for program in programs {
                values.push(self.execute(program)?);
            }
            let time = self.context.time;
            rspice_veriloga_runtime::queue_file_task(
                self.context.analog_files.as_mut(),
                task.kind,
                &values,
            );
            return self
                .context
                .analog_effect_journal()
                .record_values(task.kind, task.site, time, &values)
                .map_err(|error| VmError::AnalogTask(format!("{:?}: {error}", task.kind)));
        }
        if task.kind != AnalogTaskKind::Finish {
            return Err(VmError::AnalogTask(format!(
                "task {:?} is not executable",
                task.kind
            )));
        }
        let Some(program) = task.finish_operand() else {
            return Err(VmError::AnalogTask(
                "$finish requires one diagnostic-level operand".into(),
            ));
        };
        let diagnostic = self.execute(program)?;
        let time = self.context.time;
        self.context
            .analog_effect_journal()
            .record_finish(task.site, time, diagnostic)
            .map_err(|error| {
                VmError::AnalogTask(format!("$finish diagnostic level {diagnostic}: {error}"))
            })
    }

    /// Create a new VM with the given context.
    ///
    /// The operand stack is reserved by the first program executed, not here:
    /// a compiled route builds a VM around its context for every evaluation
    /// and executes no bytecode on it.
    pub fn new(context: &'a mut VmContext) -> Self {
        Self {
            context,
            stack: Vec::new(),
            locals: Vec::new(),
        }
    }

    /// Execute a bytecode program and return the result.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn execute(&mut self, program: &BytecodeProgram) -> Result<f64, VmError> {
        self.stack.clear();
        self.stack.reserve(32);
        self.execute_at(program, 0)
    }

    /// Continue with the exact stack produced by the instruction prefix.
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub(crate) fn execute_at(
        &mut self,
        program: &BytecodeProgram,
        mut pc: usize,
    ) -> Result<f64, VmError> {
        rspice_veriloga_runtime::vm_census!("Verilog-A bytecode VM");
        // Locals belong to this program, even after a failed evaluation.
        // Parameter-only prefixes cannot contain a local definition.
        self.locals.clear();
        let mut until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
        while let Some(instruction) = program.instructions.get(pc) {
            pc += 1;
            let skip = match instruction {
                Instruction::JumpIfFalse(skip) => {
                    if self.pop()? == 0.0 {
                        *skip
                    } else {
                        0
                    }
                }
                Instruction::Jump(skip) => *skip,
                Instruction::JumpBack(back) => {
                    // A loop's back edge polls the run's abort hook as an
                    // analog loop does.
                    until_poll -= 1;
                    if until_poll == 0 {
                        if rspice_veriloga_runtime::loop_abort::aborted() {
                            return Err(VmError::Aborted);
                        }
                        until_poll = rspice_veriloga_runtime::loop_abort::POLL_INTERVAL;
                    }
                    pc = pc.checked_sub(*back).ok_or(VmError::InvalidInstruction(
                        "backward jump is outside bytecode",
                    ))?;
                    continue;
                }
                _ => {
                    self.execute_instruction(instruction)?;
                    continue;
                }
            };
            pc = pc
                .checked_add(skip)
                .filter(|end| *end <= program.instructions.len())
                .ok_or(VmError::InvalidInstruction(
                    "conditional jump is outside bytecode",
                ))?;
        }

        self.stack
            .pop()
            .ok_or(VmError::StackUnderflow("No result on stack"))
    }

    /// Resolve a runtime array index (declared-bounds space) to a variable
    /// slot of the contiguous element run at `base`
    pub fn array_slot(raw: f64, base: usize, len: usize, lower: i64) -> Result<usize, VmError> {
        checked_array_slot(raw, base, len, lower).map_err(|error| match error {
            ArrayIndexError::NonFinite { raw } => VmError::InvalidNumericResult(format!(
                "runtime array index must be finite, got {raw}"
            )),
            ArrayIndexError::RoundedOutOfRange { raw } => VmError::InvalidRuntimeOperation(
                format!("runtime array index {raw} rounds outside the signed 64-bit index range"),
            ),
            ArrayIndexError::OutOfBounds { index } => VmError::IndexOutOfBounds {
                index,
                lower,
                upper: saturated_array_upper(lower, len),
            },
            ArrayIndexError::Empty => {
                VmError::InvalidInstruction("zero-length dynamic variable range")
            }
            ArrayIndexError::SlotOverflow => {
                VmError::InvalidInstruction("dynamic variable slot arithmetic overflow")
            }
        })
    }

    /// Make sure a limiter slot's runtime storage exists before it is read or
    /// published. Every limiter instruction addresses all eight state arrays,
    /// so one short array is as unusable as an absent slot.
    fn allocate_limiter_state(&mut self, index: usize) {
        if self.context.state_values.len() <= index
            || self.context.state_values_prev.len() <= index
            || self.context.state_values_older.len() <= index
            || self.context.state_derivatives.len() <= index
            || self.context.state_derivatives_prev.len() <= index
            || self.context.state_initialized.len() <= index
            || self.context.state_candidate_valid.len() <= index
            || self.context.state_older_candidate.len() <= index
        {
            self.context.allocate_states(index + 1);
        }
    }

    /// Keep common stack operations small enough to inline into the dispatch
    /// loop. The stateful operators and checked math share the same fallback
    /// with single-step execution and the precomputed parameter prefix.
    #[inline]
    pub(crate) fn execute_instruction(&mut self, instruction: &Instruction) -> Result<(), VmError> {
        match instruction {
            Instruction::PushConst(v) => {
                self.stack.push(*v);
            }
            Instruction::PushParam(idx) => {
                let v = self
                    .context
                    .parameters
                    .get(*idx)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing parameter slot"))?;
                self.stack.push(v);
            }
            Instruction::PushVoltage(pos, neg) => {
                let v = self.context.try_voltage(*pos, *neg)?;
                self.stack.push(v);
            }
            Instruction::PushVariable(idx) => {
                let v = self
                    .context
                    .variables
                    .get(*idx)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing variable slot"))?;
                self.stack.push(v);
            }
            Instruction::Add => self.binary_op(|a, b| a + b)?,
            Instruction::Sub => self.binary_op(|a, b| a - b)?,
            Instruction::Mul => self.binary_op(|a, b| a * b)?,
            Instruction::Div => self.binary_op(|a, b| a / b)?,
            Instruction::Neg => self.unary_op(|a| -a)?,
            Instruction::Abs => self.unary_op(|a| a.abs())?,
            Instruction::Sqrt => self.unary_op(|a| a.sqrt())?,
            _ => return self.execute_extended(instruction),
        }
        Ok(())
    }

    fn execute_extended(&mut self, instruction: &Instruction) -> Result<(), VmError> {
        match instruction {
            Instruction::PushConst(_)
            | Instruction::PushParam(_)
            | Instruction::PushVoltage(..)
            | Instruction::PushVariable(_)
            | Instruction::Add
            | Instruction::Sub
            | Instruction::Mul
            | Instruction::Div
            | Instruction::Neg
            | Instruction::Abs
            | Instruction::Sqrt => unreachable!("handled by execute_instruction"),
            Instruction::JumpIfFalse(_) | Instruction::Jump(_) | Instruction::JumpBack(_) => {
                return Err(VmError::InvalidInstruction(
                    "conditional jump requires a bytecode program",
                ));
            }
            Instruction::PushParamGiven(idx) => {
                let given = self
                    .context
                    .param_given
                    .get(*idx)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing parameter-given slot"))?;
                let v = if given != 0 { 1.0 } else { 0.0 };
                self.stack.push(v);
            }
            Instruction::PushCurrent(pos, neg) => {
                let v = self.context.try_current(*pos, *neg)?;
                self.stack.push(v);
            }
            Instruction::PushBranchCurrent(k) => {
                let v = self
                    .context
                    .branch_current_values
                    .get(*k)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing branch-current slot"))?;
                self.stack.push(v);
            }
            Instruction::PushInternalVoltage(idx) => {
                let v = self
                    .context
                    .internal_voltages
                    .get(*idx)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing internal-voltage slot"))?;
                self.stack.push(v);
            }
            Instruction::PushVariableDyn(read) => {
                let crate::codegen::VariableRead { base, len, lower } = read.as_ref();
                let raw = self
                    .stack
                    .pop()
                    .ok_or(VmError::StackUnderflow("PushVariableDyn"))?;
                let slot = Self::array_slot(raw, *base, *len, *lower)?;
                let v = self
                    .context
                    .variables
                    .get(slot)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing dynamic variable slot"))?;
                self.stack.push(v);
            }
            Instruction::PushPackedVariableDyn(read) => {
                let crate::codegen::PackedVariableRead {
                    base,
                    validity_base,
                    len,
                    layout,
                } = read.as_ref();
                let bit = self
                    .stack
                    .pop()
                    .ok_or(VmError::StackUnderflow("packed bit"))?;
                let word = self
                    .stack
                    .pop()
                    .ok_or(VmError::StackUnderflow("packed word"))?;
                let (chunk, bit) = layout.locate(word, bit).map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!("invalid packed selection: {error:?}"))
                })?;
                if layout.chunk_len() != Some(*len) {
                    return Err(VmError::InvalidInstruction("packed input shape mismatch"));
                }
                let slot = base
                    .checked_add(chunk)
                    .ok_or(VmError::InvalidInstruction("packed slot overflow"))?;
                let valid = validity_base
                    .checked_add(chunk)
                    .ok_or(VmError::InvalidInstruction("packed validity overflow"))?;
                let encoded = *self
                    .context
                    .variables
                    .get(slot)
                    .ok_or(VmError::InvalidInstruction("missing packed input"))?;
                let valid = *self
                    .context
                    .variables
                    .get(valid)
                    .ok_or(VmError::InvalidInstruction("missing packed validity"))?;
                let encoded = rspice_veriloga_runtime::checked_discrete_value(valid, encoded)
                    .map_err(|reason| VmError::InvalidRuntimeOperation(reason.into()))?;
                let value = crate::array_index::decode_packed_bit(encoded, bit)
                    .map_err(|reason| VmError::InvalidRuntimeOperation(reason.into()))?;
                self.stack.push(value);
            }
            Instruction::PushDiscreteVariableDyn(read) => {
                let crate::codegen::DiscreteVariableRead {
                    base,
                    validity_base,
                    len,
                    lower,
                } = read.as_ref();
                let raw = self
                    .stack
                    .pop()
                    .ok_or(VmError::StackUnderflow("PushDiscreteVariableDyn"))?;
                let value_slot = Self::array_slot(raw, *base, *len, *lower)?;
                let valid_slot = Self::array_slot(raw, *validity_base, *len, *lower)?;
                let value = self
                    .context
                    .variables
                    .get(value_slot)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing discrete value slot"))?;
                let valid = self.context.variables.get(valid_slot).copied().ok_or(
                    VmError::InvalidInstruction("missing discrete validity slot"),
                )?;
                let value = rspice_veriloga_runtime::checked_discrete_value(valid, value)
                    .map_err(|reason| VmError::InvalidRuntimeOperation(reason.into()))?;
                self.stack.push(value);
            }
            Instruction::PushTime => {
                self.stack.push(self.context.time);
            }
            Instruction::PushSimParamValue(parameter) => {
                self.stack.push(self.context.simparam(*parameter)?);
            }
            Instruction::PushSimParamPresent(parameter) => {
                self.stack.push(f64::from(
                    self.context
                        .simulation_parameters
                        .get_parameter(*parameter)
                        .is_some(),
                ));
            }
            Instruction::PushMfactor => {
                self.stack.push(self.context.multiplicity);
            }
            Instruction::PushPortConnected(terminal) => {
                self.stack.push(if self.context.port_connected(*terminal) {
                    1.0
                } else {
                    0.0
                });
            }
            Instruction::ZiState(layout) => {
                let operand_count = layout.validate_operand_budget().map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!("Zi runtime layout rejected: {error}"))
                })?;
                if self.stack.len() < operand_count {
                    return Err(VmError::StackUnderflow("ZiState"));
                }
                let start = self.stack.len() - operand_count;
                let output = execute_zi_state(self.context, **layout, &self.stack[start..])?;
                self.stack.truncate(start);
                self.stack.push(output);
            }
            Instruction::ZiStateDerivative(layout) => {
                let operand_count = layout.validate_operand_budget().map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!("Zi runtime layout rejected: {error}"))
                })?;
                if self.stack.len() < operand_count {
                    return Err(VmError::StackUnderflow("ZiStateDerivative"));
                }
                let start = self.stack.len() - operand_count;
                let output =
                    execute_zi_state_derivative(self.context, **layout, &self.stack[start..])?;
                self.stack.truncate(start);
                self.stack.push(output);
            }
            Instruction::PushTemperature => {
                self.stack.push(self.context.temperature);
            }
            Instruction::PushVt => {
                self.stack.push(self.context.vt());
            }
            Instruction::PushVtPerKelvin => {
                self.stack.push(self.context.thermal_voltage_per_kelvin);
            }

            // Binary operations
            Instruction::IntegerArithmetic(op) => {
                self.integer_binary_op(IntegerBinaryOperation::Arithmetic(*op))?
            }
            Instruction::DiscreteValue => {
                let value = self.pop()?;
                let validity = self.pop()?;
                let value = rspice_veriloga_runtime::checked_discrete_value(validity, value)
                    .map_err(|reason| VmError::InvalidRuntimeOperation(reason.into()))?;
                self.stack.push(value);
            }
            Instruction::ArrayIndex { lower, len } => {
                let raw = self.pop()?;
                let offset = Self::array_slot(raw, 0, *len as usize, *lower)?;
                self.stack.push(offset as f64);
            }
            Instruction::CheckedValue => {
                let derivative = self.pop()?;
                let primal = self.pop()?;
                let mut value =
                    rspice_veriloga_runtime::checked_derivative_value(primal, derivative)
                        .map_err(|reason| VmError::InvalidNumericResult(reason.into()))?;
                if let Some(tape) = self.context.small_signal_tape.as_deref_mut() {
                    value = tape.readback(value);
                }
                self.stack.push(value);
            }
            Instruction::Pow => self.binary_op(|a, b| a.va_powf(b))?,
            Instruction::Mod => self.binary_op(|a, b| a % b)?,
            Instruction::ExpTail => self.binary_op(crate::derivative_rules::exp_tail)?,
            Instruction::RemainderQuotient => {
                self.binary_op(rspice_veriloga_runtime::arithmetic::remainder_quotient)?
            }
            Instruction::Shl => self.integer_binary_op(IntegerBinaryOperation::Shl)?,
            Instruction::Shr => self.integer_binary_op(IntegerBinaryOperation::Shr)?,
            Instruction::BitAnd => self.integer_binary_op(IntegerBinaryOperation::BitAnd)?,
            Instruction::BitOr => self.integer_binary_op(IntegerBinaryOperation::BitOr)?,
            Instruction::BitXor => self.integer_binary_op(IntegerBinaryOperation::BitXor)?,

            // Unary operations
            Instruction::Exp => self.unary_op(|a| a.va_exp())?,
            Instruction::Log => self.unary_op(|a| a.va_ln())?,
            Instruction::Log10 => self.unary_op(|a| a.va_log10())?,
            Instruction::Sin => self.unary_op(|a| a.va_sin())?,
            Instruction::Cos => self.unary_op(|a| a.va_cos())?,
            Instruction::Tan => self.unary_op(|a| a.va_tan())?,
            Instruction::Sinh => self.unary_op(|a| a.va_sinh())?,
            Instruction::Cosh => self.unary_op(|a| a.va_cosh())?,
            Instruction::Tanh => self.unary_op(|a| a.va_tanh())?,

            // Two-argument functions
            Instruction::Min => self.binary_op(rspice_veriloga_runtime::rspice_min)?,
            Instruction::Max => self.binary_op(rspice_veriloga_runtime::rspice_max)?,

            // Limited exponential for convergence: linear extrapolation
            // beyond the threshold, C0 and C1 continuous there. The threshold
            // belongs to the workspace, not to this interpreter — see
            // `rspice_veriloga_runtime::rspice_limexp`.
            Instruction::Limexp => self.unary_op(rspice_veriloga_runtime::rspice_limexp)?,
            Instruction::LimitedExp => {
                self.unary_op(rspice_veriloga_runtime::rspice_limited_exp)?
            }

            // Inverse trigonometric functions
            Instruction::Asin => self.unary_op(|a| a.va_asin())?,
            Instruction::Acos => self.unary_op(|a| a.va_acos())?,
            Instruction::Atan => self.unary_op(|a| a.va_atan())?,
            Instruction::Asinh => self.unary_op(|a| a.va_asinh())?,
            Instruction::Acosh => self.unary_op(|a| a.va_acosh())?,
            Instruction::Atanh => self.unary_op(|a| a.va_atanh())?,
            Instruction::ExpM1 => self.unary_op(|a| a.va_exp_m1())?,
            Instruction::Ln1p => self.unary_op(|a| a.va_ln_1p())?,
            Instruction::Atan2 => self.binary_op(|y, x| y.va_atan2(x))?,
            Instruction::Hypot => self.binary_op(f64::va_hypot)?,
            Instruction::TangentProduct(op) => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(op.operands())
                    .ok_or(VmError::StackUnderflow("tangent product"))?;
                let inputs = &self.stack[start..];
                let output = self
                    .context
                    .small_signal_tape
                    .as_deref_mut()
                    .and_then(|tape| tape.product(*op, inputs))
                    .unwrap_or_else(|| op.evaluate(inputs));
                self.stack.truncate(start);
                self.stack.push(output);
            }
            Instruction::SumProductsDiv(terms) => {
                let count = terms.checked_mul(2).and_then(|n| n.checked_add(1)).ok_or(
                    VmError::InvalidInstruction("sum-products quotient count overflow"),
                )?;
                let start = self
                    .stack
                    .len()
                    .checked_sub(count)
                    .ok_or(VmError::StackUnderflow("sum-products quotient"))?;
                let divisor = self.stack[start + count - 1];
                let (pairs, remainder) = self.stack[start..start + count - 1].as_chunks::<2>();
                debug_assert!(remainder.is_empty());
                let result = rspice_veriloga_runtime::arithmetic::sum_products_div(pairs, divisor);
                self.stack.truncate(start);
                self.stack.push(result);
            }

            // Rounding functions
            Instruction::Floor => self.unary_op(|a| a.floor())?,
            Instruction::Ceil => self.unary_op(|a| a.ceil())?,

            // Power function (2-argument: base^exponent)
            Instruction::FnPow => self.binary_op(|base, exp| base.va_powf(exp))?,

            // Conditional: if cond != 0, use then_val, else else_val
            Instruction::IfElse => {
                let else_val = self.pop()?;
                let then_val = self.pop()?;
                let cond = self.pop()?;
                let result = if cond != 0.0 { then_val } else { else_val };
                self.stack.push(result);
            }

            // Comparison operations (return 1.0 for true, 0.0 for false)
            Instruction::Gt => self.binary_op(|a, b| if a > b { 1.0 } else { 0.0 })?,
            Instruction::Lt => self.binary_op(|a, b| if a < b { 1.0 } else { 0.0 })?,
            Instruction::Ge => self.binary_op(|a, b| if a >= b { 1.0 } else { 0.0 })?,
            Instruction::Le => self.binary_op(|a, b| if a <= b { 1.0 } else { 0.0 })?,
            Instruction::Eq => self.binary_op(|a, b| if a == b { 1.0 } else { 0.0 })?,
            Instruction::Ne => self.binary_op(|a, b| if a != b { 1.0 } else { 0.0 })?,

            // Logical operations
            Instruction::And => {
                self.binary_op(|a, b| if a != 0.0 && b != 0.0 { 1.0 } else { 0.0 })?
            }
            Instruction::Or => {
                self.binary_op(|a, b| if a != 0.0 || b != 0.0 { 1.0 } else { 0.0 })?
            }
            Instruction::Not => self.unary_op(|a| if a == 0.0 { 1.0 } else { 0.0 })?,

            Instruction::RowIntegratedDdt => {
                self.pop()?;
                self.stack.push(0.0);
            }
            Instruction::RowIntegratedDdtDerivative => {
                self.pop()?;
                self.pop()?;
                self.stack.push(0.0);
            }
            Instruction::StoreLocal(local) => {
                let value = self.pop()?;
                if let Some(slot) = self.locals.get_mut(*local) {
                    *slot = value;
                } else {
                    // Definitions normally arrive in order. A skipped
                    // conditional arm can leave gaps in the numbering.
                    if *local > self.locals.len() {
                        self.locals.resize(*local, 0.0);
                    }
                    self.locals.push(value);
                }
            }
            Instruction::LoadLocal(local) => {
                let value = self
                    .locals
                    .get(*local)
                    .copied()
                    .ok_or(VmError::InvalidInstruction(
                        "local read before it is stored",
                    ))?;
                self.stack.push(value);
            }

            // State-based ddt using the transient solver's companion rule.
            Instruction::DdtState(idx) => {
                let current_value = self.pop()?;
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Derivative, *idx)
                {
                    let output = frame.primal(site, current_value, None, None);
                    self.stack.push(output);
                    return Ok(());
                }
                if !self.context.evaluation_mode.dynamic_operators_enabled()
                    || (matches!(self.context.analysis_type, 1 | 3)
                        && !self.context.analysis_phase.is_equilibrium())
                {
                    if !current_value.is_finite() {
                        return Err(VmError::InvalidNumericResult(
                            "ddt input is not finite".into(),
                        ));
                    }
                    self.stack.push(0.0);
                    return Ok(());
                }
                if self.context.state_values.len() <= *idx {
                    self.context.allocate_states(*idx + 1);
                }
                if self.context.samples_landing()
                    && self.context.state_candidate_valid[*idx] == INTEGRATION_CANDIDATE_VALID
                {
                    self.stack.push(self.context.state_derivatives[*idx]);
                    return Ok(());
                }
                if !self.context.integration_coefficients().active && !current_value.is_finite() {
                    // A static solve stamps nothing for a `ddt`: a charge that
                    // is not finite there does not fail the trial and leaves
                    // no candidate, as on the native route.
                    let status = &mut self.context.state_candidate_valid[*idx];
                    if *status != INTEGRATION_CANDIDATE_NONE {
                        *status = INTEGRATION_CANDIDATE_IDLE;
                    }
                    self.stack.push(0.0);
                    return Ok(());
                }
                self.context.state_candidate_valid[*idx] = INTEGRATION_CANDIDATE_FAILED;
                let candidate = rspice_veriloga_runtime::evaluate_generated_ddt_candidate(
                    self.context.ddt_coefficients(*idx).into(),
                    current_value,
                    rspice_veriloga_runtime::GeneratedDdtAcceptedHistory {
                        initialized: self.context.state_initialized[*idx],
                        value_previous: self.context.state_values_prev[*idx],
                        value_older: self.context.state_values_older[*idx],
                        derivative_previous: self.context.state_derivatives_prev[*idx],
                    },
                )
                .map_err(|error| VmError::InvalidNumericResult(error.to_string()))?;
                self.context.state_values[*idx] = current_value;
                self.context.state_derivatives[*idx] = candidate.value;
                self.context.state_older_candidate[*idx] = candidate.previous;
                self.context.state_candidate_valid[*idx] = INTEGRATION_CANDIDATE_VALID;
                self.stack.push(candidate.value);
            }

            // The VM and JIT use the same checked companion arithmetic as
            // generated Rust. Evaluation publishes only speculative lanes.
            Instruction::IdtState(idx) | Instruction::IdtModState(idx) => {
                use rspice_veriloga_runtime::{
                    GeneratedDdtCoefficients, GeneratedIdtAcceptedHistory,
                    evaluate_generated_idt_candidate, evaluate_generated_idtmod_candidate,
                };
                let wrapped = matches!(instruction, Instruction::IdtModState(_));
                let (modulus, offset) = if wrapped {
                    let offset = self.pop()?;
                    (self.pop()?, offset)
                } else {
                    (1.0, 0.0)
                };
                let ic = self.pop()?;
                let input = self.pop()?;
                let kind = if wrapped {
                    PeriodicOperatorKind::WrappedIntegral
                } else {
                    PeriodicOperatorKind::Integral
                };
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(kind, *idx)
                {
                    let output = frame.primal(site, input, Some(ic), None);
                    // An `idtmod` is supplied its integral and pushes it
                    // wrapped.
                    let output = if wrapped {
                        frame.wrapped(output, modulus, offset).map_err(|error| {
                            VmError::InvalidNumericResult(format!("idtmod state {idx}: {error}"))
                        })?
                    } else {
                        output
                    };
                    self.stack.push(output);
                    return Ok(());
                }
                if self.context.samples_landing()
                    && self.context.state_candidate_valid.get(*idx)
                        == Some(&INTEGRATION_CANDIDATE_VALID)
                {
                    let integral = self.context.state_values[*idx];
                    // The outgoing rate lives in the isolated image until
                    // acceptance. Both kinds of integral use it for trap.
                    self.context.state_derivatives[*idx] = input;
                    let held = if wrapped {
                        super::context::sample_idtmod(
                            self.context.idtmod_origins.get(idx),
                            integral,
                            modulus,
                            offset,
                        )?
                    } else {
                        integral
                    };
                    self.stack.push(held);
                    return Ok(());
                }
                let static_dae = !self.context.evaluation_mode.dynamic_operators_enabled();
                let frozen = static_dae
                    || (matches!(self.context.analysis_type, 1 | 3)
                        && !self.context.analysis_phase.is_equilibrium());
                let (coefficients, history) = if frozen {
                    (
                        GeneratedDdtCoefficients::inactive(),
                        GeneratedIdtAcceptedHistory {
                            initialized: false,
                            integral_previous: 0.0,
                            integral_older: 0.0,
                            input_previous: 0.0,
                        },
                    )
                } else {
                    if self.context.state_values.len() <= *idx {
                        self.context.allocate_states(*idx + 1);
                    }
                    self.context.state_candidate_valid[*idx] = INTEGRATION_CANDIDATE_FAILED;
                    (
                        self.context.state_integration_coefficients().into(),
                        GeneratedIdtAcceptedHistory {
                            initialized: self.context.state_initialized[*idx],
                            integral_previous: self.context.state_values_prev[*idx],
                            integral_older: self.context.state_values_older[*idx],
                            input_previous: self.context.state_derivatives_prev[*idx],
                        },
                    )
                };
                let (value, previous) = if wrapped {
                    let origin = if frozen {
                        &rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO
                    } else {
                        let state = self.context.idtmod_origins.entry(*idx).or_default();
                        state.candidate = None;
                        &state.accepted
                    };
                    let candidate = evaluate_generated_idtmod_candidate(
                        coefficients,
                        input,
                        ic,
                        modulus,
                        offset,
                        history,
                        origin,
                    )
                    .map_err(|error| {
                        VmError::InvalidNumericResult(format!("idtmod state {idx}: {error}"))
                    })?;
                    if let Some(tape) = self.context.small_signal_tape.as_deref_mut() {
                        tape.record_origin(
                            *idx,
                            &candidate.origin,
                            input,
                            candidate.value,
                            modulus,
                            offset,
                        );
                    }
                    if !frozen {
                        self.context.idtmod_origins.get_mut(idx).unwrap().candidate =
                            Some(candidate.origin);
                    }
                    (candidate.value, candidate.previous)
                } else {
                    let candidate =
                        evaluate_generated_idt_candidate(coefficients, input, ic, history)
                            .map_err(|error| {
                                VmError::InvalidNumericResult(format!("idt state {idx}: {error}"))
                            })?;
                    (
                        candidate.value,
                        if history.initialized {
                            history.integral_previous
                        } else {
                            ic
                        },
                    )
                };
                let value = if static_dae {
                    let retained = if self.context.state_candidate_valid.get(*idx)
                        == Some(&INTEGRATION_CANDIDATE_VALID)
                    {
                        self.context.state_values.get(*idx).copied()
                    } else if self.context.state_initialized.get(*idx) == Some(&true) {
                        self.context.state_values_prev.get(*idx).copied()
                    } else {
                        Some(value)
                    };
                    retained.filter(|value| value.is_finite()).ok_or_else(|| {
                        VmError::InvalidNumericResult(format!(
                            "static integral state {idx} has no finite retained value"
                        ))
                    })?
                } else {
                    value
                };
                if !frozen {
                    self.context.state_values[*idx] = value;
                    self.context.state_derivatives[*idx] = input;
                    self.context.state_older_candidate[*idx] = previous;
                    self.context.state_candidate_valid[*idx] = INTEGRATION_CANDIDATE_VALID;
                }
                self.stack.push(value);
            }

            Instruction::DdtDerivativeState(idx) => {
                let input = self.pop()?;
                let primal = self.pop()?;
                if !self.frames_noise(PeriodicOperatorKind::Derivative, *idx)
                    && let Some(tape) = self.context.small_signal_tape.as_deref_mut()
                {
                    let output = tape.cut(Cut::Derivative(*idx), input);
                    self.stack.push(output);
                    return Ok(());
                }
                // A static solve stamps nothing for a `ddt`, so neither its
                // charge nor the charge's derivative can fail the trial.
                if self.context.periodic_frame.is_none()
                    && self.context.evaluation_mode.dynamic_operators_enabled()
                    && (!matches!(self.context.analysis_type, 1 | 3)
                        || self.context.analysis_phase.is_equilibrium())
                    && !self.context.integration_coefficients().active
                {
                    self.stack.push(0.0);
                    return Ok(());
                }
                if !input.is_finite() || !primal.is_finite() {
                    return Err(VmError::InvalidNumericResult(
                        "ddt derivative operands must be finite".into(),
                    ));
                }
                self.context
                    .charge_ledger
                    .record(*idx, self.context.derivative_column, input);
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Derivative, *idx)
                {
                    let column = self.context.derivative_column;
                    let tangent = frame.derivative(site, column, input, 0.0);
                    self.stack.push(tangent);
                    return Ok(());
                }
                if !self.context.evaluation_mode.dynamic_operators_enabled()
                    || self.context.samples_landing()
                    || (matches!(self.context.analysis_type, 1 | 3)
                        && !self.context.analysis_phase.is_equilibrium())
                {
                    self.stack.push(0.0);
                    return Ok(());
                }
                let initialized = self
                    .context
                    .state_initialized
                    .get(*idx)
                    .copied()
                    .ok_or(VmError::InvalidInstruction("missing ddt derivative state"))?;
                if self.context.state_candidate_valid.get(*idx)
                    != Some(&INTEGRATION_CANDIDATE_VALID)
                {
                    return Err(VmError::InvalidInstruction(
                        "ddt derivative requires its current primal candidate",
                    ));
                }
                let value = rspice_veriloga_runtime::evaluate_generated_ddt_derivative(
                    self.context.ddt_coefficients(*idx).into(),
                    initialized,
                    input,
                )
                .map_err(|error| VmError::InvalidNumericResult(error.to_string()))?;
                self.stack.push(value);
            }
            Instruction::IdtDerivativeState(idx) | Instruction::IdtModDerivativeState(idx) => {
                use rspice_veriloga_runtime::{
                    GeneratedIdtModBranch, evaluate_generated_idt_derivative,
                    evaluate_generated_idtmod_derivative,
                };
                let wrapped = matches!(instruction, Instruction::IdtModDerivativeState(_));
                let modulus_derivative = if wrapped { self.pop()? } else { 0.0 };
                let ic_derivative = self.pop()?;
                let input_derivative = self.pop()?;
                let offset = if wrapped { self.pop()? } else { 0.0 };
                let modulus = if wrapped { self.pop()? } else { 1.0 };
                let value = self.pop()?;
                let kind = if wrapped {
                    PeriodicOperatorKind::WrappedIntegral
                } else {
                    PeriodicOperatorKind::Integral
                };
                if !self.frames_noise(kind, *idx)
                    && let Some(tape) = self.context.small_signal_tape.as_deref()
                {
                    let origin = tape.origin(*idx).or_else(|| {
                        self.context
                            .idtmod_origins
                            .get(idx)
                            .and_then(|state| state.candidate.as_ref())
                    });
                    let modulus_term = crate::small_signal::circular_modulus_term(
                        wrapped,
                        origin,
                        value,
                        modulus,
                        offset,
                        modulus_derivative,
                    );
                    let tape = self
                        .context
                        .small_signal_tape
                        .as_deref_mut()
                        .expect("checked above");
                    let output = match modulus_term {
                        Ok(term) => {
                            tape.integral_cut(
                                *idx,
                                input_derivative,
                                wrapped,
                                value,
                                modulus,
                                offset,
                            ) + term
                        }
                        Err(error) => tape.fail(error),
                    };
                    self.stack.push(output);
                    return Ok(());
                }
                if [
                    value,
                    modulus,
                    offset,
                    input_derivative,
                    ic_derivative,
                    modulus_derivative,
                ]
                .iter()
                .any(|value| !value.is_finite())
                {
                    return Err(VmError::InvalidNumericResult(
                        "integral derivative operands must be finite".into(),
                    ));
                }
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(kind, *idx)
                {
                    // Between wraps the wrapped value moves with its
                    // integral. An `idtmod`'s initial condition fixes no
                    // periodic value, and a modulus that moves marks the
                    // site as a moving initial condition marks an `idt`.
                    let parameter = if wrapped {
                        modulus_derivative
                    } else {
                        ic_derivative
                    };
                    let column = self.context.derivative_column;
                    let tangent = frame.derivative(site, column, input_derivative, parameter);
                    self.stack.push(tangent);
                    return Ok(());
                }
                if !self.context.evaluation_mode.dynamic_operators_enabled()
                    || (matches!(self.context.analysis_type, 1 | 3)
                        && !self.context.analysis_phase.is_equilibrium())
                {
                    self.stack.push(0.0);
                    return Ok(());
                }
                let initialized = self.context.state_initialized.get(*idx).copied().ok_or(
                    VmError::InvalidInstruction("missing integral derivative state"),
                )?;
                if self.context.state_candidate_valid.get(*idx)
                    != Some(&INTEGRATION_CANDIDATE_VALID)
                {
                    return Err(VmError::InvalidInstruction(
                        "integral derivative requires its current primal candidate",
                    ));
                }
                if self.context.samples_landing() {
                    let origin = self
                        .context
                        .idtmod_origins
                        .get(idx)
                        .and_then(|s| s.candidate.as_ref());
                    self.stack.push(crate::small_signal::circular_modulus_term(
                        wrapped,
                        origin,
                        self.context.state_values[*idx],
                        modulus,
                        offset,
                        modulus_derivative,
                    )?);
                    return Ok(());
                }
                let coefficients = self.context.state_integration_coefficients().into();
                let result = if wrapped {
                    let origin = self
                        .context
                        .idtmod_origins
                        .get(idx)
                        .and_then(|state| state.candidate.as_ref())
                        .ok_or(VmError::InvalidInstruction(
                            "missing circular-integrator candidate origin",
                        ))?;
                    evaluate_generated_idtmod_derivative(
                        coefficients,
                        initialized,
                        [input_derivative, ic_derivative, modulus_derivative],
                        GeneratedIdtModBranch {
                            origin,
                            value,
                            modulus,
                            offset,
                        },
                    )
                    .map_err(|error| VmError::InvalidNumericResult(error.to_string()))
                } else {
                    evaluate_generated_idt_derivative(
                        coefficients,
                        initialized,
                        [input_derivative, ic_derivative],
                    )
                    .map_err(|error| VmError::InvalidNumericResult(error.to_string()))
                };
                self.stack.push(result?);
            }

            // Companion Jacobian factor for idt: a * dt (0 at DC)
            Instruction::IdtJacobian => {
                if let Some(tape) = self.context.small_signal_tape.as_deref_mut() {
                    let input = self
                        .stack
                        .pop()
                        .ok_or(VmError::StackUnderflow("IdtJacobian"))?;
                    let output = tape.cut(Cut::Integral(None), input);
                    self.stack.push(output);
                    return Ok(());
                }
                let coefficients = self.context.state_integration_coefficients();
                let dynamic = self.context.evaluation_mode.dynamic_operators_enabled()
                    && (!matches!(self.context.analysis_type, 1 | 3)
                        || self.context.analysis_phase.is_equilibrium());
                self.unary_op(|a| {
                    if dynamic && coefficients.active {
                        a / coefficients.derivative_scale
                    } else {
                        0.0
                    }
                })?
            }

            Instruction::TableDerivativeApply(table_id)
            | Instruction::TableHigherDerivativeApply(table_id, _) => {
                let order = match instruction {
                    Instruction::TableHigherDerivativeApply(_, order) => *order,
                    _ => crate::codegen::TableDerivative::First,
                };
                let derivative = self.pop()?;
                let input = self.pop()?;
                let table = self
                    .context
                    .lookup_tables
                    .get(*table_id)
                    .ok_or(VmError::InvalidInstruction("missing lookup table"))?;
                let value = table
                    .apply_table_derivative(input, derivative, order)
                    .map_err(|error| VmError::InvalidNumericResult(error.to_string()))?;
                self.stack.push(value);
            }

            // $limit function: bounds value change per Newton iteration
            // Stack: [new_value, step_limit] -> [limited_value]
            // Tracks the previous *iteration* value in the state slot (the
            // old implementation read the never-written previous-timestep
            // array, clamping against zero forever).
            Instruction::LimitState(idx) => {
                let step_limit = self.pop()?;
                let new_value = self.pop()?;

                if !self.context.evaluation_mode.limiting_enabled() {
                    self.stack.push(new_value);
                    return Ok(());
                }

                let previous = self.context.limiter_previous(*idx, new_value)?;
                let limited_value = rspice_veriloga_runtime::arithmetic::default_limit_candidate(
                    new_value, previous, step_limit,
                );
                if !limited_value.is_finite() {
                    return Err(VmError::InvalidNumericResult(
                        "$limit requires finite values and a finite nonnegative step".into(),
                    ));
                }

                self.allocate_limiter_state(*idx);
                self.context.publish_limiter(*idx, new_value, limited_value);
                self.stack.push(limited_value);
            }

            // A named limiter's previous Newton iterate. Probe and
            // small-signal evaluation bypass limiting, and then the previous
            // value *is* the proposal: the body computes with no history and
            // the publish below returns the proposal unchanged.
            Instruction::NamedLimiterPrevious(idx) => {
                let proposed = self.pop()?;
                if !self.context.evaluation_mode.limiting_enabled() {
                    self.stack.push(proposed);
                    return Ok(());
                }
                self.allocate_limiter_state(*idx);
                let previous = self.context.limiter_previous(*idx, proposed)?;
                self.stack.push(previous);
            }

            // Publish what the named limiter's body admitted for this
            // iterate. The proposal is kept underneath the candidate so a
            // bypassed limiter can return it without reading state.
            Instruction::NamedLimiterStore(idx) => {
                let candidate = self.pop()?;
                let proposed = self.pop()?;
                if !self.context.evaluation_mode.limiting_enabled() {
                    self.stack.push(proposed);
                    return Ok(());
                }
                if !proposed.is_finite() || !candidate.is_finite() {
                    return Err(VmError::InvalidNumericResult(
                        "$limit proposed value and candidate must be finite".into(),
                    ));
                }
                self.allocate_limiter_state(*idx);
                self.context.publish_limiter(*idx, proposed, candidate);
                self.stack.push(candidate);
            }

            // TableLookup: linear interpolation in lookup table
            // Stack: [input_value] -> [interpolated_value]
            // Uses context.lookup_tables for table storage
            Instruction::SystemCall { site, operands } => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(*operands as usize)
                    .ok_or(VmError::StackUnderflow("system function"))?;
                let value = self
                    .context
                    .call_system_function(*site, &self.stack[start..])
                    .map_err(VmError::InvalidRuntimeOperation)?;
                self.stack.truncate(start);
                self.stack.push(value);
            }
            Instruction::SystemOutput { site, index } => {
                let fallback = self.pop()?;
                self.stack
                    .push(self.context.system_function_output(*site, *index, fallback));
            }
            Instruction::TableGrid {
                slot,
                dimensions,
                orders,
            } => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(usize::from(*dimensions))
                    .ok_or(VmError::StackUnderflow("table grid"))?;
                let grid = self
                    .context
                    .lookup_tables
                    .get(*slot)
                    .and_then(|t| t.grid.as_ref())
                    .ok_or(VmError::InvalidInstruction("missing table grid"))?;
                let value = grid
                    .evaluate(&self.stack[start..], *orders)
                    .map_err(VmError::InvalidNumericResult)?;
                self.stack.truncate(start);
                self.stack.push(value);
            }
            Instruction::TableLookup(table_id) => {
                let input = self.pop()?;
                let table = self
                    .context
                    .lookup_tables
                    .get(*table_id)
                    .ok_or(VmError::InvalidInstruction("missing lookup table"))?;
                let result = table
                    .evaluate(input)
                    .map_err(|refusal| VmError::InvalidNumericResult(refusal.to_string()))?;
                self.stack.push(result);
            }

            // AbsDelayState: transport delay with circular buffer
            // Stack: [expr_value, delay_time] -> [delayed_value]
            // Uses context.delay_buffers for storage
            Instruction::AbsDelayState(buffer_id) => {
                let delay_time = self.pop()?;
                let current_value = self.pop()?;
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Delay, *buffer_id)
                {
                    let output = frame.primal(site, current_value, None, Some(delay_time));
                    self.stack.push(output);
                    return Ok(());
                }
                let current_time = self.context.time;
                let is_transient = self.context.analysis_type == 2;

                let buffer = self
                    .context
                    .delay_buffers
                    .get_mut(*buffer_id)
                    .ok_or_else(|| {
                        VmError::InvalidRuntimeConfiguration(format!(
                            "absdelay buffer {buffer_id} is not preallocated"
                        ))
                    })?;
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    buffer
                        .static_dae(
                            current_time,
                            current_value,
                            delay_time,
                            None,
                            DelayAction::Value,
                        )
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else if !is_transient {
                    buffer
                        .eval_operating_point(current_time, current_value, delay_time, None)
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else {
                    buffer
                        .eval_before_arrival(
                            current_time,
                            current_value,
                            delay_time,
                            None,
                            DelayAction::Value,
                        )
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                };

                self.stack.push(result);
            }
            Instruction::AbsDelayStateMax(buffer_id) => {
                let max_delay = self.pop()?;
                let delay_time = self.pop()?;
                let current_value = self.pop()?;
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Delay, *buffer_id)
                {
                    let _ = max_delay;
                    let output = frame.primal(site, current_value, None, Some(delay_time));
                    self.stack.push(output);
                    return Ok(());
                }
                let current_time = self.context.time;
                let is_transient = self.context.analysis_type == 2;
                let buffer = self
                    .context
                    .delay_buffers
                    .get_mut(*buffer_id)
                    .ok_or_else(|| {
                        VmError::InvalidRuntimeConfiguration(format!(
                            "absdelay buffer {buffer_id} is not preallocated"
                        ))
                    })?;
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    buffer
                        .static_dae(
                            current_time,
                            current_value,
                            delay_time,
                            Some(max_delay),
                            DelayAction::Value,
                        )
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else if is_transient {
                    buffer
                        .eval_before_arrival(
                            current_time,
                            current_value,
                            delay_time,
                            Some(max_delay),
                            DelayAction::Value,
                        )
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else {
                    buffer
                        .eval_operating_point(
                            current_time,
                            current_value,
                            delay_time,
                            Some(max_delay),
                        )
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                };
                self.stack.push(result);
            }
            Instruction::AbsDelayStateDerivative(buffer_id)
            | Instruction::AbsDelayStateDerivativeMax(buffer_id)
            | Instruction::AbsDelayStateMixedDerivative(buffer_id)
            | Instruction::AbsDelayStateMixedDerivativeMax(buffer_id) => {
                let mixed = matches!(
                    instruction,
                    Instruction::AbsDelayStateMixedDerivative(_)
                        | Instruction::AbsDelayStateMixedDerivativeMax(_)
                );
                let max_delay = if matches!(
                    instruction,
                    Instruction::AbsDelayStateDerivativeMax(_)
                        | Instruction::AbsDelayStateMixedDerivativeMax(_)
                ) {
                    Some(self.pop()?)
                } else {
                    None
                };
                let delay_derivative = self.pop()?;
                let delay_time = self.pop()?;
                let input_derivative = self.pop()?;
                let input = self.pop()?;
                if self.context.small_signal_tape.is_some()
                    && !self.frames_noise(PeriodicOperatorKind::Delay, *buffer_id)
                {
                    let delay = self
                        .context
                        .delay_buffers
                        .get(*buffer_id)
                        .ok_or_else(|| {
                            VmError::InvalidRuntimeConfiguration(format!(
                                "absdelay buffer {buffer_id} is not preallocated"
                            ))
                        })
                        .and_then(|buffer| {
                            buffer
                                .small_signal_delay(self.context.time, input, delay_time, max_delay)
                                .map_err(|error| {
                                    VmError::InvalidNumericResult(format!("absdelay: {error}"))
                                })
                        });
                    let tape = self
                        .context
                        .small_signal_tape
                        .as_deref_mut()
                        .expect("checked above");
                    // VAMS 2023 4.5.7 holds the delay constant in small-signal
                    // analyses, so neither its partial nor the mixed action
                    // carries a tangent.
                    let output = match delay {
                        Err(error) => tape.fail(error),
                        Ok(_) if mixed => 0.0,
                        Ok(delay) => tape.cut(
                            Cut::Delay {
                                buffer: *buffer_id,
                                delay,
                            },
                            input_derivative,
                        ),
                    };
                    self.stack.push(output);
                    return Ok(());
                }
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Delay, *buffer_id)
                {
                    // A second-order action carries no first-order tangent.
                    let tangent = if mixed {
                        0.0
                    } else {
                        let column = self.context.derivative_column;
                        frame.derivative(site, column, input_derivative, delay_derivative)
                    };
                    self.stack.push(tangent);
                    return Ok(());
                }
                let action =
                    DelayAction::from_direction(Some([input_derivative, delay_derivative]), mixed);
                let current_time = self.context.time;
                let is_transient = self.context.analysis_type == 2;
                let buffer = self
                    .context
                    .delay_buffers
                    .get_mut(*buffer_id)
                    .ok_or_else(|| {
                        VmError::InvalidRuntimeConfiguration(format!(
                            "absdelay buffer {buffer_id} is not preallocated"
                        ))
                    })?;
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    buffer
                        .static_dae(current_time, input, delay_time, max_delay, action)
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else if is_transient {
                    buffer
                        .eval_before_arrival(current_time, input, delay_time, max_delay, action)
                        .map_err(VmError::InvalidRuntimeConfiguration)?
                } else {
                    buffer
                        .small_signal_delay(current_time, input, delay_time, max_delay)
                        .map_err(VmError::InvalidRuntimeConfiguration)?;
                    if mixed { 0.0 } else { input_derivative }
                };
                self.stack.push(result);
            }

            // TransitionState: piecewise-linear signal smoothing
            // Stack: [expr, delay, rise_time, fall_time] -> [filtered]
            Instruction::TransitionState(filter_id) => {
                let fall_time = self.pop()?;
                let rise_time = self.pop()?;
                let delay = self.pop()?;
                let input = self.pop()?;
                let time = self.context.time;
                if self.context.transition_filters.len() <= *filter_id {
                    if !self.context.evaluation_mode.dynamic_operators_enabled() {
                        return Err(VmError::InvalidInstruction(
                            "missing static transition filter",
                        ));
                    }
                    self.context
                        .transition_filters
                        .resize_with(*filter_id + 1, Default::default);
                }
                let sample = self.context.samples_landing();
                let filter = &mut self.context.transition_filters[*filter_id];
                let result = if sample {
                    filter
                        .event_sample(input, time, delay, rise_time, fall_time)
                        .map(|evaluation| evaluation.output)
                } else if !self.context.evaluation_mode.dynamic_operators_enabled()
                    && matches!(self.context.analysis_type, 0..=4)
                {
                    filter
                        .static_dae_with_input_coefficient(input, time, delay, rise_time, fall_time)
                        .map(|evaluation| evaluation.output)
                } else {
                    match self.context.analysis_type {
                        2 => filter.eval(input, time, delay, rise_time, fall_time),
                        // DC and explicit initial-condition analysis pass the
                        // input through while retaining the final Newton
                        // candidate as the direct-transient seed.
                        0 | 4 => {
                            filter.eval_operating_point(input, time, delay, rise_time, fall_time)
                        }
                        // AC/noise use the LRM's approximate unity small-signal
                        // transfer without perturbing accepted time-domain state.
                        1 | 3 => super::filters::TransitionFilter::validate_operands(
                            input, time, delay, rise_time, fall_time,
                        )
                        .map(|()| input),
                        // Not a value this iterate produced: the analysis code
                        // is the same for every point of the analysis, so the
                        // refusal cannot be cured by a smaller step.
                        analysis_type => {
                            return Err(VmError::InvalidRuntimeOperation(format!(
                                "transition received invalid analysis type {analysis_type}"
                            )));
                        }
                    }
                }
                .map_err(|error| VmError::InvalidNumericResult(format!("transition: {error}")))?;

                self.stack.push(result);
            }
            Instruction::TransitionStateDerivative(filter_id) => {
                let fall_time = self.pop()?;
                let rise_time = self.pop()?;
                let delay = self.pop()?;
                let input_derivative = self.pop()?;
                let input = self.pop()?;
                if self.context.small_signal_tape.is_some() {
                    // `transition` passes a small signal through unchanged.
                    self.stack.push(input_derivative);
                    return Ok(());
                }
                let filter = self.context.transition_filters.get(*filter_id).ok_or(
                    VmError::InvalidInstruction("missing transition derivative filter"),
                )?;
                let result = if self.context.samples_landing() {
                    filter.event_sample_derivative(
                        input,
                        input_derivative,
                        self.context.time,
                        delay,
                        rise_time,
                        fall_time,
                    )
                } else if !self.context.evaluation_mode.dynamic_operators_enabled()
                    && matches!(self.context.analysis_type, 0..=4)
                {
                    filter.static_dae_derivative(
                        input,
                        input_derivative,
                        self.context.time,
                        delay,
                        rise_time,
                        fall_time,
                    )
                } else {
                    filter.eval_derivative(
                        input,
                        input_derivative,
                        self.context.time,
                        delay,
                        rise_time,
                        fall_time,
                        self.context.analysis_type,
                    )
                }
                .map_err(|error| {
                    VmError::InvalidNumericResult(format!("transition derivative: {error}"))
                })?;
                self.stack.push(result);
            }

            // SlewState: slew rate limiting
            // Stack: [expr, max_pos_slew, max_neg_slew] -> [limited]
            Instruction::SlewState(filter_id) => {
                let max_neg_slew = self.pop()?;
                let max_pos_slew = self.pop()?;
                let input = self.pop()?;
                let time = self.context.time;

                let NormalizedSlewRates::Limited(rates) =
                    normalize_slew_rates(Some(max_pos_slew), Some(max_neg_slew))
                        .map_err(|error| VmError::InvalidNumericResult(format!("slew: {error}")))?
                else {
                    return Err(VmError::InvalidInstruction(
                        "stateful slew instruction encoded passthrough rates",
                    ));
                };
                if self.context.slew_filters.len() <= *filter_id {
                    if !self.context.evaluation_mode.dynamic_operators_enabled() {
                        return Err(VmError::InvalidInstruction("missing static slew filter"));
                    }
                    self.context
                        .slew_filters
                        .resize_with(*filter_id + 1, Default::default);
                }
                let analysis_type = self.context.analysis_type;
                let sample = self.context.samples_landing();
                let filter = &mut self.context.slew_filters[*filter_id];
                if sample && let Some(value) = filter.event_sample(time) {
                    self.stack.push(value);
                    return Ok(());
                }
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled()
                    && matches!(analysis_type, 0..=4)
                {
                    filter
                        .static_dae_with_input_coefficient(input, time)
                        .map_err(VmError::InvalidNumericResult)?
                        .output
                } else {
                    match analysis_type {
                        2 => filter.eval(input, time, rates),
                        // DC and explicit initial-condition analysis establish
                        // the seed promoted when transient integration starts.
                        0 | 4 => filter.eval_operating_point(input, time),
                        // AC/noise are read-only small-signal evaluations. They
                        // must not publish an OP candidate or perturb checkpoint
                        // readiness/later transient startup.
                        1 | 3 => input,
                        _ => {
                            return Err(VmError::InvalidRuntimeConfiguration(format!(
                                "slew received invalid analysis type {analysis_type}"
                            )));
                        }
                    }
                };

                self.stack.push(result);
            }
            Instruction::SlewStateDerivative(filter_id) => {
                let max_neg_slew_derivative = self.pop()?;
                let max_neg_slew = self.pop()?;
                let max_pos_slew_derivative = self.pop()?;
                let max_pos_slew = self.pop()?;
                let input_derivative = self.pop()?;
                let input = self.pop()?;
                let NormalizedSlewRates::Limited(rates) =
                    normalize_slew_rates(Some(max_pos_slew), Some(max_neg_slew)).map_err(
                        |error| VmError::InvalidNumericResult(format!("slew derivative: {error}")),
                    )?
                else {
                    return Err(VmError::InvalidInstruction(
                        "stateful slew derivative encoded passthrough rates",
                    ));
                };
                let filter = self
                    .context
                    .slew_filters
                    .get(*filter_id)
                    .ok_or(VmError::InvalidInstruction("missing slew filter"))?;
                if self.context.samples_landing()
                    && filter.event_sample(self.context.time).is_some()
                {
                    self.stack.push(0.0);
                    return Ok(());
                }
                if self.context.small_signal_tape.is_some() {
                    let gain = filter.small_signal_input_gain();
                    self.stack.push(gain * input_derivative);
                    return Ok(());
                }
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled()
                    && matches!(self.context.analysis_type, 0..=4)
                {
                    filter
                        .static_dae_derivative(
                            input,
                            input_derivative,
                            max_pos_slew_derivative,
                            max_neg_slew_derivative,
                            self.context.time,
                        )
                        .map_err(VmError::InvalidNumericResult)?
                } else {
                    match self.context.analysis_type {
                        2 => filter.eval_derivative(
                            input,
                            input_derivative,
                            max_pos_slew_derivative,
                            max_neg_slew_derivative,
                            self.context.time,
                            rates,
                        ),
                        0 | 1 | 3 | 4 => input_derivative,
                        analysis_type => {
                            return Err(VmError::InvalidRuntimeConfiguration(format!(
                                "slew derivative received invalid analysis type {analysis_type}"
                            )));
                        }
                    }
                };
                self.stack.push(result);
            }

            // CrossState: threshold crossing detection
            // Stack: [expr, direction, time_tol, expr_tol, enable] -> [0 or 1]
            Instruction::CrossState(detector_id) => {
                let enable = self.pop()?;
                let expr_tol = self.pop()?;
                let time_tol = self.pop()?;
                let direction = self.pop()?;
                let value = self.pop()?;
                let time = self.context.time;
                let direction = event_integer_operand("cross direction", direction)?;
                let enabled = event_integer_operand("cross enable", enable)? != 0;
                let is_transient = self.context.analysis_type == 2;
                if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    let result =
                        super::CrossDetector::observe_event(value, time, time_tol, expr_tol)
                            .map_err(|error| {
                                VmError::InvalidNumericResult(format!(
                                    "cross observation failed: {error}"
                                ))
                            })?;
                    self.stack.push(result);
                    return Ok(());
                }

                if self.context.cross_detectors.len() <= *detector_id {
                    self.context
                        .cross_detectors
                        .resize_with(*detector_id + 1, Default::default);
                }
                let detector = &mut self.context.cross_detectors[*detector_id];
                let crossed = detector
                    .eval_event(value, time, direction, time_tol, expr_tol, enabled)
                    .map_err(|error| {
                        VmError::InvalidNumericResult(format!("cross evaluation failed: {error}"))
                    })?;

                // Cross events only trigger in transient analysis.
                let result = if is_transient {
                    self.context.gate_analog_event(crossed)
                } else {
                    0.0
                };

                self.stack.push(result);
            }

            // LastCrossingState: interpolated time of the last zero crossing
            // Stack: [expr, direction] -> [time or -1]
            Instruction::LastCrossingState(detector_id) => {
                let direction = self.pop()?;
                let value = self.pop()?;
                let direction = event_integer_operand("last_crossing direction", direction)?;
                if self.context.cross_detectors.len() <= *detector_id {
                    self.context
                        .cross_detectors
                        .resize_with(*detector_id + 1, Default::default);
                }
                let detector = &mut self.context.cross_detectors[*detector_id];
                let crossing_time = detector
                    .eval_last_crossing(value, self.context.time, direction)
                    .map_err(|error| {
                        VmError::InvalidNumericResult(format!(
                            "last_crossing evaluation failed: {error}"
                        ))
                    })?;
                let observed = self.context.analysis_type == 2
                    || !self.context.evaluation_mode.dynamic_operators_enabled();
                self.stack.push(if observed { crossing_time } else { -1.0 });
            }

            // WhiteNoise: white noise source
            // Stack: [power] -> [0]
            // In time domain, noise returns 0
            Instruction::WhiteNoise => {
                let _power = self.pop()?;
                // Noise contributes to AC noise analysis, not time domain
                self.stack.push(0.0);
            }

            // FlickerNoise: 1/f flicker noise
            // Stack: [power, exponent] -> [0]
            Instruction::FlickerNoise => {
                let _exponent = self.pop()?;
                let _power = self.pop()?;
                // Noise contributes to AC noise analysis, not time domain
                self.stack.push(0.0);
            }

            // Analysis: check current analysis type
            // Stack: [] -> [0 or 1]
            // analysis_type encoding: 0=dc, 1=ac, 2=tran, 3=noise, 4=ic
            Instruction::Analysis(analysis_str_id) => {
                let bit = 1_u32.checked_shl(u32::from(*analysis_str_id)).unwrap_or(0);
                self.stack
                    .push(f64::from(self.context.analysis_query_mask() & bit != 0));
            }

            // AboveState: initial-positive and rising crossing event detection
            // Stack: [expr, time_tol, expr_tol, enable] -> [0 or 1]
            Instruction::AboveState(detector_id) => {
                let enable = self.pop()?;
                let expr_tol = self.pop()?;
                let time_tol = self.pop()?;
                let value = self.pop()?;
                if !enable.is_finite() {
                    return Err(VmError::InvalidNumericResult(
                        "above enable must be finite".into(),
                    ));
                }
                if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    let result = super::CrossDetector::observe_event(
                        value,
                        self.context.time,
                        time_tol,
                        expr_tol,
                    )
                    .map_err(|error| {
                        VmError::InvalidNumericResult(format!("above observation failed: {error}"))
                    })?;
                    self.stack.push(result);
                    return Ok(());
                }
                if self.context.cross_detectors.len() <= *detector_id {
                    self.context
                        .cross_detectors
                        .resize_with(*detector_id + 1, Default::default);
                }
                let is_static = self.context.analysis_query_mask() & (1 << 5) != 0;
                let detector = &mut self.context.cross_detectors[*detector_id];
                let enabled = enable != 0.0;
                let result = if is_static {
                    detector.eval_above_static(
                        value,
                        self.context.time,
                        time_tol,
                        expr_tol,
                        enabled,
                    )
                } else {
                    detector.eval_above(value, self.context.time, time_tol, expr_tol, enabled)
                }
                .map_err(|error| {
                    VmError::InvalidNumericResult(format!("above evaluation failed: {error}"))
                })?;
                let result = self.context.gate_analog_event(result);
                self.stack.push(result);
            }

            // TimerState: one-shot or periodic timer event
            // Stack: [start_time, period, time_tol, enable] -> [0 or 1]
            Instruction::TimerState(timer_id) => {
                let enable = self.pop()?;
                let time_tol = self.pop()?;
                let period = self.pop()?;
                let start_time = self.pop()?;
                if self.context.analysis_type != 2 {
                    if !matches!(self.context.analysis_type, 0 | 1 | 3 | 4) {
                        return Err(VmError::InvalidRuntimeConfiguration(format!(
                            "timer received invalid analysis type {}",
                            self.context.analysis_type
                        )));
                    }
                    // `timer` is a transient event source. In particular, a
                    // one-shot at t=0 must not execute its event body during
                    // the equilibrium solve used by DC, AC, noise, or IC.
                    self.stack.push(0.0);
                    return Ok(());
                }
                if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    self.stack.push(0.0);
                    return Ok(());
                }
                let timestep = self.context.timestep();
                let (result, next_event) = crate::vm::timer_site_evaluation(
                    [start_time, period, time_tol, enable],
                    *timer_id,
                    Some((&mut self.context.timer_firings, self.context.event_deferral)),
                    self.context.time,
                    timestep,
                    self.context.timer_accepted_time,
                )?;
                if let Some(next_event) = next_event {
                    self.context.request_timer_event(next_event);
                }
                let result = self.context.timer_firings.gate(
                    &mut self.context.event_deferral,
                    *timer_id,
                    result,
                )?;
                self.stack.push(result);
            }

            // LaplaceState: Laplace transfer function (both ZP and ND forms)
            // Stack: [input] -> [filtered_output]
            Instruction::LaplaceState(filter_id) => {
                let input = self.pop()?;
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Laplace, *filter_id)
                {
                    let output = frame.primal(site, input, None, None);
                    self.stack.push(output);
                    return Ok(());
                }
                let coefficients = self.context.state_integration_coefficients();
                let sample = self.context.samples_landing();
                let filter = self
                    .context
                    .laplace_filters
                    .get_mut(*filter_id)
                    .ok_or(VmError::InvalidInstruction("missing laplace filter"))?;
                let result = if sample {
                    filter.event_sample(input)
                } else if !self.context.evaluation_mode.dynamic_operators_enabled() {
                    filter.static_dae_output(input)
                } else if self.context.analysis_type == 2 && coefficients.active {
                    filter.step_with_integration(input, coefficients)
                } else if self.context.analysis_type == 2 {
                    // Startup solves an equilibrium candidate that acceptance
                    // seeds as history; a static observation never seeds it.
                    filter.dc_candidate(input)
                } else {
                    filter.dc_output(input)
                }
                .map_err(|error| {
                    VmError::classified(
                        error.is_iterate_dependent(),
                        format!("Laplace filter {filter_id}: {error}"),
                    )
                })?;
                self.stack.push(result);
            }
            // Read-only Laplace Jacobian action. Active transient integration
            // uses the coefficient of the current companion-rule input;
            // equilibrium and other analyses use the filter's DC action.
            // Static DAE observations retain only the direct input action.
            Instruction::LaplaceStateDerivative(filter_id) => {
                let input_derivative = self.pop()?;
                if !self.frames_noise(PeriodicOperatorKind::Laplace, *filter_id)
                    && let Some(tape) = self.context.small_signal_tape.as_deref_mut()
                    && !tape.capturing_readbacks()
                {
                    let output = tape.cut(Cut::Laplace(*filter_id), input_derivative);
                    self.stack.push(output);
                    return Ok(());
                }
                if let Some(frame) = self.context.periodic_frame.as_deref_mut()
                    && let Some(site) = frame.site(PeriodicOperatorKind::Laplace, *filter_id)
                {
                    let column = self.context.derivative_column;
                    let tangent = frame.derivative(site, column, input_derivative, 0.0);
                    self.stack.push(tangent);
                    return Ok(());
                }
                let coefficients = self.context.state_integration_coefficients();
                let filter = self
                    .context
                    .laplace_filters
                    .get(*filter_id)
                    .ok_or(VmError::InvalidInstruction("missing laplace filter"))?;
                let result = if !self.context.evaluation_mode.dynamic_operators_enabled()
                    || self.context.samples_landing()
                {
                    filter
                        .static_dae_input_action(input_derivative)
                        .map_err(|error| {
                            VmError::classified(
                                error.is_iterate_dependent(),
                                format!("Laplace derivative {filter_id}: {error}"),
                            )
                        })?
                } else if self.context.analysis_type == 2 && coefficients.active {
                    let gain = filter.transient_input_gain(coefficients).map_err(|error| {
                        VmError::classified(
                            error.is_iterate_dependent(),
                            format!("Laplace derivative {filter_id}: {error}"),
                        )
                    })?;
                    let result = gain * input_derivative;
                    if !result.is_finite()
                        || (result == 0.0 && gain != 0.0 && input_derivative != 0.0)
                    {
                        return Err(VmError::InvalidNumericResult(format!(
                            "Laplace derivative {filter_id}: input action is not representable"
                        )));
                    }
                    result
                } else {
                    filter.dc_output(input_derivative).map_err(|error| {
                        VmError::classified(
                            error.is_iterate_dependent(),
                            format!("Laplace derivative {filter_id}: {error}"),
                        )
                    })?
                };
                self.stack.push(result);
            }
        }
        Ok(())
    }

    /// Pop a value from the stack.
    #[inline]
    fn pop(&mut self) -> Result<f64, VmError> {
        self.stack
            .pop()
            .ok_or(VmError::StackUnderflow("Stack underflow"))
    }

    /// Apply a unary operation.
    #[inline]
    fn unary_op<F>(&mut self, f: F) -> Result<(), VmError>
    where
        F: FnOnce(f64) -> f64,
    {
        let a = self
            .stack
            .last_mut()
            .ok_or(VmError::StackUnderflow("Stack underflow"))?;
        *a = f(*a);
        Ok(())
    }

    /// Apply a binary operation.
    #[inline]
    fn binary_op<F>(&mut self, f: F) -> Result<(), VmError>
    where
        F: FnOnce(f64, f64) -> f64,
    {
        let b = self.pop()?;
        self.unary_op(|a| f(a, b))
    }

    #[inline]
    fn integer_binary_op(&mut self, operation: IntegerBinaryOperation) -> Result<(), VmError> {
        let right = self.pop()?;
        let left = self.pop()?;
        let value = integer_binary(operation, left, right).map_err(VmError::integer_operation)?;
        self.stack.push(value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::IntegrationCoefficients;

    #[test]
    fn locals_do_not_survive_a_previous_program_or_failed_trial() {
        use Instruction::*;
        let mut context = VmContext::default();
        let mut vm = Vm::new(&mut context);
        let read = BytecodeProgram {
            instructions: vec![LoadLocal(0)],
        };
        let mut program = BytecodeProgram {
            instructions: vec![PushConst(3.0), StoreLocal(0), LoadLocal(0)],
        };
        assert_eq!(vm.execute(&program).unwrap(), 3.0);
        assert!(matches!(
            vm.execute(&read),
            Err(VmError::InvalidInstruction(_))
        ));
        program.instructions.push(Add);
        assert!(vm.execute(&program).is_err());
        assert!(matches!(
            vm.execute(&read),
            Err(VmError::InvalidInstruction(_))
        ));
    }

    fn execute(instructions: Vec<Instruction>) -> Result<f64, VmError> {
        let mut context = VmContext::default();
        let mut vm = Vm::new(&mut context);
        vm.execute(&BytecodeProgram { instructions })
    }

    fn execute_with_context(
        context: &mut VmContext,
        instructions: Vec<Instruction>,
    ) -> Result<f64, VmError> {
        let mut vm = Vm::new(context);
        vm.execute(&BytecodeProgram { instructions })
    }

    #[test]
    fn stack_arithmetic_preserves_operand_order_and_checks_missing_operands() {
        use Instruction::{Abs, Div, Neg, PushConst, Sqrt, Sub};

        let mut context = VmContext::default();
        let mut vm = Vm::new(&mut context);
        for instruction in [Neg, Abs, Sqrt, Sub, Div] {
            assert!(matches!(
                vm.execute_instruction(&instruction),
                Err(VmError::StackUnderflow(_))
            ));
        }
        vm.execute_instruction(&PushConst(2.)).unwrap();
        assert!(matches!(
            vm.execute_instruction(&Sub),
            Err(VmError::StackUnderflow(_))
        ));
        assert!(vm.stack.is_empty());

        let program = BytecodeProgram {
            instructions: vec![PushConst(14.), PushConst(2.), Sub, PushConst(3.), Div],
        };
        assert_eq!(vm.execute(&program), Ok(4.));
        let zero = execute(vec![PushConst(0.), Neg, Sqrt]).unwrap();
        assert_eq!(zero.to_bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn integer_instructions_follow_the_shared_32_bit_contract() {
        assert_eq!(
            execute(vec![
                Instruction::PushConst(-16.0),
                Instruction::PushConst(2.0),
                Instruction::Shr,
            ]),
            Ok(1_073_741_820.0)
        );
        assert_eq!(
            execute(vec![
                Instruction::PushConst(1_073_741_824.0),
                Instruction::PushConst(1.0),
                Instruction::Shl,
            ]),
            Ok(f64::from(i32::MIN))
        );
        assert_eq!(
            execute(vec![
                Instruction::PushConst(5.5),
                Instruction::PushConst(3.0),
                Instruction::BitAnd,
            ]),
            Ok(2.0)
        );
    }

    /// Both halves fail closed; only one of them is worth retrying.
    ///
    /// A non-finite operand is what an overshooting iterate produced and the
    /// next one may not, so it is rejectable. A finite operand that rounds
    /// outside the signed 32-bit range is what the module's arithmetic
    /// computes at every point the solver could offer, so walking the
    /// convergence ladder only delays the same message.
    #[test]
    fn integer_instructions_fail_closed_without_panicking() {
        for (left, right, iterate_dependent) in [
            (f64::NAN, 1.0, true),
            (f64::INFINITY, 1.0, true),
            (1.0, f64::NAN, true),
            (1.0, f64::from(i32::MAX) + 0.5, false),
        ] {
            let error = execute(vec![
                Instruction::PushConst(left),
                Instruction::PushConst(right),
                Instruction::Shl,
            ])
            .expect_err("invalid integer operation must fail");
            assert_eq!(
                matches!(error, VmError::InvalidNumericResult(_)),
                iterate_dependent,
                "{left} << {right}: {error:?}"
            );
        }
    }

    #[test]
    fn event_integer_operands_are_exact_and_invalid_directions_are_inactive() {
        let cross = |value, direction, enable| {
            vec![
                Instruction::PushConst(value),
                Instruction::PushConst(direction),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(enable),
                Instruction::CrossState(0),
            ]
        };
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.time = 0.0;
        assert_eq!(
            execute_with_context(&mut context, cross(-1.0, 2.0, 1.0)),
            Ok(0.0)
        );
        context.cross_detectors[0].commit();
        context.time = 1.0;
        assert_eq!(
            execute_with_context(&mut context, cross(1.0, 2.0, 1.0)),
            Ok(0.0),
            "a direction other than -1, 0, or +1 generates no event"
        );

        // A finite operand that is not an integer is the module's own
        // arithmetic and refuses the same way at every point; a NaN is the
        // iterate's, and a smaller step may not produce one.
        for (direction, enable, iterate_dependent) in
            [(0.6, 1.0, false), (1.0, 0.5, false), (f64::NAN, 1.0, true)]
        {
            let error = execute_with_context(&mut context, cross(1.0, direction, enable))
                .expect_err("non-integer event operands must fail closed");
            assert_eq!(
                matches!(error, VmError::InvalidNumericResult(_)),
                iterate_dependent,
                "direction {direction}, enable {enable}: {error:?}"
            );
        }
    }

    #[test]
    fn timer_events_are_transient_only() {
        let timer = || {
            vec![
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::TimerState(0),
            ]
        };

        for analysis_type in [0, 1, 3, 4] {
            let mut context = VmContext::default();
            context.analysis_type = analysis_type;
            assert_eq!(
                execute_with_context(&mut context, timer()),
                Ok(0.0),
                "analysis {analysis_type}"
            );
            assert_eq!(context.timer_event_step_bound(), None);
        }

        let mut transient = VmContext::default();
        transient.analysis_type = 2;
        assert_eq!(execute_with_context(&mut transient, timer()), Ok(1.0));
    }

    #[test]
    fn inverse_hyperbolic_instructions_use_stable_library_operations() {
        let tiny = 4.076_064_268_724_245e-15;
        let asinh = execute(vec![Instruction::PushConst(tiny), Instruction::Asinh])
            .expect("asinh instruction");
        let atanh = execute(vec![Instruction::PushConst(tiny), Instruction::Atanh])
            .expect("atanh instruction");
        let acosh_input = 1.0 + f64::EPSILON;
        let acosh = execute(vec![
            Instruction::PushConst(acosh_input),
            Instruction::Acosh,
        ])
        .expect("acosh instruction");

        // 256-bit MPFR references for the exact binary64 inputs. Some host
        // libraries miss one ulp even for the nearly linear cases.
        assert_eq!(asinh.to_bits(), tiny.to_bits());
        assert_eq!(atanh.to_bits(), tiny.to_bits());
        assert_eq!(acosh.to_bits(), 0x3e56_a09e_667f_3bcc);
        assert_ne!(
            asinh.to_bits(),
            (tiny + (tiny * tiny + 1.0).sqrt()).ln().to_bits(),
            "the former expanded formula loses low-order input information"
        );
    }

    #[test]
    fn missing_runtime_storage_is_a_vm_error() {
        let zi = crate::codegen::ZiRuntimeLayout::unit_coefficients(0);
        for (storage, instructions) in [
            ("parameter slot", vec![Instruction::PushParam(0)]),
            ("$param_given slot", vec![Instruction::PushParamGiven(0)]),
            ("variable slot", vec![Instruction::PushVariable(0)]),
            (
                "internal voltage slot",
                vec![Instruction::PushInternalVoltage(0)],
            ),
            (
                "branch current slot",
                vec![Instruction::PushBranchCurrent(0)],
            ),
            (
                "dynamic variable slot",
                vec![
                    Instruction::PushConst(1.0),
                    Instruction::push_variable_dyn(0, 1, 1),
                ],
            ),
            (
                "lookup table",
                vec![Instruction::PushConst(0.5), Instruction::TableLookup(0)],
            ),
            (
                "zi filter",
                vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::ZiState(Box::new(zi)),
                ],
            ),
            (
                "laplace filter",
                vec![Instruction::PushConst(1.0), Instruction::LaplaceState(0)],
            ),
        ] {
            let err = execute(instructions)
                .expect_err("missing runtime storage must not evaluate as a default value");
            assert!(
                matches!(err, VmError::InvalidInstruction(_)),
                "missing {storage}: expected invalid instruction error, got {err:?}"
            );
        }
    }

    #[test]
    fn terminal_voltage_to_ground_evaluates_from_context() {
        let mut context = VmContext::new(1);
        context.voltages[0] = 3.25;

        let value = execute_with_context(
            &mut context,
            vec![Instruction::PushVoltage(
                0,
                crate::expr_converter::GROUND_NODE,
            )],
        )
        .expect("terminal-to-ground voltage should evaluate");

        assert_eq!(value, 3.25);
    }

    #[test]
    fn missing_internal_node_voltage_in_push_voltage_is_a_vm_error() {
        let mut context = VmContext::new(1);

        let err = execute_with_context(
            &mut context,
            vec![Instruction::PushVoltage(
                1,
                crate::expr_converter::GROUND_NODE,
            )],
        )
        .expect_err("missing internal-node voltage must not evaluate as zero");

        assert!(
            matches!(err, VmError::InvalidInstruction(_)),
            "expected invalid instruction error, got {err:?}"
        );
    }

    #[test]
    fn terminal_pair_current_uses_exact_pair_and_orientation() {
        let mut context = VmContext::new(2);
        context.currents.push(123.0);
        context.set_branch_current(0, 1, 4.25);

        let forward = execute_with_context(&mut context, vec![Instruction::PushCurrent(0, 1)])
            .expect("exact terminal-pair current should evaluate");
        assert_eq!(forward, 4.25);

        let reverse = execute_with_context(&mut context, vec![Instruction::PushCurrent(1, 0)])
            .expect("reverse terminal-pair current should evaluate");
        assert_eq!(reverse, -4.25);
    }

    #[test]
    fn terminal_to_ground_current_uses_exact_pair_and_orientation() {
        let mut context = VmContext::new(2);
        context.set_branch_current(0, crate::expr_converter::GROUND_NODE, 3.5);

        let forward = execute_with_context(
            &mut context,
            vec![Instruction::PushCurrent(
                0,
                crate::expr_converter::GROUND_NODE,
            )],
        )
        .expect("terminal-to-ground current should evaluate");
        assert_eq!(forward, 3.5);

        let reverse = execute_with_context(
            &mut context,
            vec![Instruction::PushCurrent(
                crate::expr_converter::GROUND_NODE,
                0,
            )],
        )
        .expect("ground-to-terminal current should evaluate");
        assert_eq!(reverse, -3.5);
    }

    #[test]
    fn missing_terminal_pair_current_is_a_vm_error() {
        let mut context = VmContext::new(2);
        context.currents.push(123.0);

        let err = execute_with_context(&mut context, vec![Instruction::PushCurrent(0, 1)])
            .expect_err("missing terminal-pair current must not alias first current");

        assert!(
            matches!(err, VmError::InvalidInstruction(_)),
            "expected invalid instruction error, got {err:?}"
        );
    }

    #[test]
    fn dynamic_array_index_rejects_nonfinite_and_unrepresentable_values() {
        for raw in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = Vm::array_slot(raw, 0, 1, 0)
                .expect_err("non-finite array indices must fail closed");
            assert!(matches!(error, VmError::InvalidNumericResult(_)));
        }

        // A finite index outside the representable range is the same refusal
        // at every iterate: it is structural, not a rejectable trial.
        let error = Vm::array_slot(9_223_372_036_854_775_808.0, 0, 1, 0)
            .expect_err("unrepresentable rounded array indices must fail closed");
        assert!(matches!(error, VmError::InvalidRuntimeOperation(_)));
    }

    /// The classification of one runtime refusal, for every producer the three
    /// executable routes share.
    ///
    /// The interpreter, the native backend and the generated Rust all call
    /// these same three predicates — the interpreter through
    /// [`VmError::classified`], native through `EvalContext::record_classified`
    /// and `record_vm_error`, generated Rust through
    /// `GeneratedEvalContext::integer_result` and
    /// `generated_veriloga_stamp_error` — so a row of this table cannot mean
    /// one thing on one route and another on the next. That is the whole point
    /// of splitting at the producer: it is the only place that still holds the
    /// value, and a consumer reclassifying by message text is how the three
    /// routes drifted apart in the first place.
    #[test]
    fn every_shared_producer_splits_a_refusal_the_same_way_for_every_route() {
        use crate::integer_runtime::IntegerRuntimeError;
        use crate::laplace::LaplaceError;
        use crate::zfilter::ZiFilterError;

        // Integer conversion and arithmetic: only a non-finite operand is the
        // iterate's. Rounding outside the signed 32-bit range, dividing by
        // zero and zero to a negative power refuse identically at every point.
        for (error, iterate_dependent) in [
            (
                IntegerRuntimeError::NonFiniteOperand { value: f64::NAN },
                true,
            ),
            (
                IntegerRuntimeError::OperandOutOfRange { value: 1.0e30 },
                false,
            ),
            (IntegerRuntimeError::DivisionByZero, false),
            (IntegerRuntimeError::ModulusByZero, false),
            (
                IntegerRuntimeError::ZeroToNegativePower { exponent: -3 },
                false,
            ),
        ] {
            assert_eq!(
                error.is_non_finite_operand(),
                iterate_dependent,
                "{error:?}"
            );
        }

        // Zi and Laplace: Verilog-AMS requires every argument of these filters
        // but the input to be a constant expression, so a definition, a
        // singular DC gain and inconsistent accepted state all fail the same
        // way at every iterate. Only the evaluation of the input is the
        // iterate's.
        for (error, iterate_dependent) in [
            (
                ZiFilterError::InvalidDefinition("coefficient".into()),
                false,
            ),
            (ZiFilterError::SingularDc, false),
            (ZiFilterError::InvalidEvaluation("input".into()), true),
            (ZiFilterError::InvalidState("history".into()), false),
        ] {
            assert_eq!(error.is_iterate_dependent(), iterate_dependent, "{error:?}");
        }
        for (error, iterate_dependent) in [
            (LaplaceError::InvalidDefinition("poles".into()), false),
            (LaplaceError::SingularSystem("dc"), false),
            (LaplaceError::InvalidEvaluation("input".into()), true),
        ] {
            assert_eq!(error.is_iterate_dependent(), iterate_dependent, "{error:?}");
        }

        // And the one constructor every interpreter site goes through.
        assert!(matches!(
            VmError::classified(true, "x".into()),
            VmError::InvalidNumericResult(_)
        ));
        assert!(matches!(
            VmError::classified(false, "x".into()),
            VmError::InvalidRuntimeOperation(_)
        ));
    }

    /// An event-control operand that is not an integer: which half of the
    /// refusal a Newton retry could ever cure.
    #[test]
    fn an_event_integer_operand_splits_the_non_finite_case_from_the_rest() {
        for raw in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = event_integer_operand("cross direction", raw)
                .expect_err("a non-finite event operand must fail closed");
            assert!(
                matches!(error, VmError::InvalidNumericResult(_)),
                "{raw}: {error:?}"
            );
        }
        // Finite and not an integer, and finite and outside the signed 32-bit
        // range: the module computes the same value at every point the solver
        // could offer, so walking the ladder only delays this message.
        for raw in [1.5, -0.25, 1.0e30, -1.0e30] {
            let error = event_integer_operand("cross direction", raw)
                .expect_err("a non-integer event operand must fail closed");
            assert!(
                matches!(error, VmError::InvalidRuntimeOperation(_)),
                "{raw}: {error:?}"
            );
        }
        assert_eq!(event_integer_operand("cross direction", -1.0), Ok(-1));
    }

    /// The same split for ordinary integer arithmetic inside an expression.
    #[test]
    fn an_integer_operation_splits_the_non_finite_case_from_the_rest() {
        let mut context = VmContext::default();
        let mut vm = Vm::new(&mut context);
        vm.stack.push(f64::NAN);
        vm.stack.push(1.0);
        let error = vm
            .integer_binary_op(IntegerBinaryOperation::BitAnd)
            .expect_err("a non-finite integer operand must fail closed");
        assert!(
            matches!(error, VmError::InvalidNumericResult(_)),
            "{error:?}"
        );

        vm.stack.clear();
        vm.stack.push(1.0);
        vm.stack.push(0.0);
        let error = vm
            .integer_binary_op(IntegerBinaryOperation::Arithmetic(
                crate::integer_runtime::IntegerArithmeticOperation::Div,
            ))
            .expect_err("integer division by zero must fail closed");
        assert!(
            matches!(error, VmError::InvalidRuntimeOperation(_)),
            "{error:?}"
        );
    }

    /// A `transition` asked for an analysis the operator has no rule for is a
    /// property of the analysis, not of the iterate.
    #[test]
    fn a_transition_in_an_unknown_analysis_is_structural() {
        let mut context = VmContext::default();
        context
            .transition_filters
            .push(crate::vm::TransitionFilter::default());
        context.analysis_type = 9;
        let mut vm = Vm::new(&mut context);
        let error = vm
            .execute(&BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0e-9),
                    Instruction::PushConst(1.0e-9),
                    Instruction::TransitionState(0),
                ],
            })
            .expect_err("an unknown analysis type must fail closed");
        assert!(
            matches!(error, VmError::InvalidRuntimeOperation(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("invalid analysis type 9"));
    }

    #[test]
    fn dynamic_array_index_rejects_malformed_layout_arithmetic() {
        assert!(matches!(
            Vm::array_slot(0.0, 0, 0, 0),
            Err(VmError::InvalidInstruction(_))
        ));
        assert!(matches!(
            Vm::array_slot(1.0, usize::MAX, 2, 0),
            Err(VmError::InvalidInstruction(_))
        ));
    }

    #[test]
    fn zi_runtime_rejects_an_over_budget_layout_before_stack_arithmetic() {
        let layout = crate::codegen::ZiRuntimeLayout {
            filter_id: 0,
            numerator: crate::codegen::ZiPolynomialLayout::Coefficients { len: 1020 },
            denominator: crate::codegen::ZiPolynomialLayout::Coefficients { len: 1 },
            direct_assignment: false,
        };
        let error = execute(vec![Instruction::ZiState(Box::new(layout))])
            .expect_err("a tampered over-budget Zi instruction must fail closed");

        // The layout is rejected by its own shape, at every iterate alike, so
        // no Newton retry can make it executable.
        assert!(matches!(error, VmError::InvalidRuntimeOperation(_)));
        assert!(error.to_string().contains("platform-uniform maximum 1024"));
    }

    #[test]
    fn omitted_maxdelay_freezes_the_first_accepted_positive_delay() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_delay_buffers(1);
        let program = |input, delay| {
            vec![
                Instruction::PushConst(input),
                Instruction::PushConst(delay),
                Instruction::AbsDelayState(0),
            ]
        };

        for (time, input) in [(0.0, 1.0), (1.0, 2.0)] {
            context.time = time;
            context.begin_stateful_evaluation();
            execute_with_context(&mut context, program(input, 0.25))
                .expect("positive-delay transient candidate");
            context
                .advance_state()
                .expect("accept positive-delay transient candidate");
        }

        context.time = 2.0;
        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(&mut context, program(3.0, 2.0)).expect("frozen-delay evaluation"),
            2.75,
            "without maxdelay, the first accepted td must remain frozen"
        );
    }

    #[test]
    fn absdelay_requires_preallocated_transient_storage() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        let error = execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.25),
                Instruction::AbsDelayState(0),
            ],
        )
        .expect_err("malformed bytecode must not allocate absdelay state while evaluating");
        assert!(matches!(error, VmError::InvalidRuntimeConfiguration(_)));
        assert!(error.to_string().contains("not preallocated"));
    }

    #[test]
    fn absdelay_maxdelay_derivative_uses_exact_interpolation_coefficients() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_delay_buffers(1);
        let primal = |input| {
            vec![
                Instruction::PushConst(input),
                Instruction::PushConst(0.5),
                Instruction::PushConst(2.0),
                Instruction::AbsDelayStateMax(0),
            ]
        };
        for (time, input) in [(0.0, 0.0), (1.0, 10.0)] {
            context.time = time;
            context.begin_stateful_evaluation();
            execute_with_context(&mut context, primal(input)).expect("absdelay history sample");
            context
                .advance_state()
                .expect("accept absdelay history sample");
        }

        context.time = 2.0;
        context.begin_stateful_evaluation();
        let derivative = execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(20.0),
                Instruction::PushConst(2.0),
                Instruction::PushConst(0.5),
                Instruction::PushConst(3.0),
                Instruction::PushConst(2.0),
                Instruction::AbsDelayStateDerivativeMax(0),
            ],
        )
        .expect("exact absdelay derivative");
        assert_eq!(derivative, -29.0);

        context.begin_stateful_evaluation();
        let clamped = execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(20.0),
                Instruction::PushConst(2.0),
                Instruction::PushConst(4.0),
                Instruction::PushConst(3.0),
                Instruction::PushConst(2.0),
                Instruction::AbsDelayStateDerivativeMax(0),
            ],
        )
        .expect("clamped absdelay derivative");
        assert_eq!(clamped, 0.0, "clamped td has zero derivative coefficient");
    }

    /// A singular Laplace system is a property of the transfer function and
    /// the timestep, not of the input, so it is structural on every route.
    ///
    /// An ideal integrator has no DC equilibrium at any iterate, and a
    /// state-space solve that is singular for `(A, dt)` is singular for every
    /// input the solver could offer. Both used to walk the whole convergence
    /// ladder — every dt cut in transient, source stepping, pseudo-transient
    /// and gmin in DC — before reporting the message they already had at the
    /// first iterate. `LaplaceError::is_iterate_dependent` is what the
    /// interpreter, the native helpers and the small-signal VM all ask.
    #[test]
    fn singular_laplace_evaluations_are_typed_vm_errors() {
        let mut dc_context = VmContext::default();
        dc_context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 0.0])
                .expect("ideal integrator is valid in transient"),
        );
        let error = execute_with_context(
            &mut dc_context,
            vec![Instruction::PushConst(1.0), Instruction::LaplaceState(0)],
        )
        .expect_err("integrator DC equilibrium is singular");
        assert!(
            matches!(error, VmError::InvalidRuntimeOperation(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("DC equilibrium"));

        let mut transient_context = VmContext::default();
        transient_context.analysis_type = 2;
        transient_context.try_set_timestep(1.0).unwrap();
        transient_context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::new(vec![vec![1.0]], vec![1.0], vec![1.0], 0.0)
                .expect("well-formed state-space filter"),
        );
        let error = execute_with_context(
            &mut transient_context,
            vec![Instruction::PushConst(1.0), Instruction::LaplaceState(0)],
        )
        .expect_err("singular transient state solve must fail");
        assert!(
            matches!(error, VmError::InvalidRuntimeOperation(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("transient"));
    }

    #[test]
    fn transient_laplace_inactive_integration_seeds_the_first_step_on_acceptance() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.try_set_timestep(0.0).unwrap();
        context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::integrator(1.0)
                .expect("first-order low-pass realization"),
        );
        let program = |input| vec![Instruction::PushConst(input), Instruction::LaplaceState(0)];

        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(&mut context, program(4.0)).expect("t=0 DC candidate"),
            4.0
        );
        assert_eq!(context.laplace_filters[0].checkpoint().state, vec![0.0]);

        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(&mut context, program(6.0)).expect("replacement t=0 DC candidate"),
            6.0
        );
        context
            .advance_state()
            .expect("accept the final operating-point candidate");
        assert_eq!(context.laplace_filters[0].checkpoint().state, vec![6.0]);

        context.set_timestep(0.5);
        context.begin_stateful_evaluation();
        let first_step = execute_with_context(&mut context, program(2.0))
            .expect("first positive transient step");
        assert!((first_step - (14.0 / 3.0)).abs() <= 1.0e-12);
    }

    #[test]
    fn laplace_derivative_matches_transient_primal_finite_difference_and_is_read_only() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.try_set_timestep(0.5).unwrap();
        let mut filter = crate::laplace::StateSpaceFilter::integrator(1.0)
            .expect("first-order low-pass realization");
        filter
            .set_initial_state(&[0.25])
            .expect("matching accepted state");
        context.laplace_filters.push(filter);

        let derivative = execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(1.0),
                Instruction::LaplaceStateDerivative(0),
            ],
        )
        .expect("read-only transient derivative");
        assert!((derivative - 1.0 / 3.0).abs() <= 8.0 * f64::EPSILON);
        assert_eq!(context.laplace_filters[0].checkpoint().state, vec![0.25]);

        let base = context.laplace_filters[0].clone();
        let epsilon = 1.0e-6;
        let mut primal = |input| {
            context.laplace_filters[0] = base.clone();
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(input), Instruction::LaplaceState(0)],
            )
            .expect("finite transient primal")
        };
        let upper = primal(0.75 + epsilon);
        let lower = primal(0.75 - epsilon);
        let finite_difference = (upper - lower) / (2.0 * epsilon);
        assert!((finite_difference - derivative).abs() <= 1.0e-9);

        context.laplace_filters[0] = base;
        let primal_candidate = execute_with_context(
            &mut context,
            vec![Instruction::PushConst(0.75), Instruction::LaplaceState(0)],
        )
        .expect("publish transient primal candidate");
        assert!((primal_candidate - 5.0 / 12.0).abs() <= 1.0e-12);
        execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(1.0),
                Instruction::LaplaceStateDerivative(0),
            ],
        )
        .expect("derivative must preserve in-flight primal candidate");
        context
            .advance_state()
            .expect("accept the preserved primal candidate");
        assert!((context.laplace_filters[0].checkpoint().state[0] - 5.0 / 12.0).abs() <= 1.0e-12);
    }

    #[test]
    fn changing_companion_rule_invalidates_a_laplace_candidate() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(0.5).expect("a representable interval"),
            )
            .expect("valid Backward Euler rule");
        let mut filter = crate::laplace::StateSpaceFilter::integrator(1.0)
            .expect("first-order low-pass realization");
        filter
            .set_initial_state(&[0.25])
            .expect("matching accepted state");
        context.laplace_filters.push(filter);

        context.begin_stateful_evaluation();
        execute_with_context(
            &mut context,
            vec![Instruction::PushConst(1.0), Instruction::LaplaceState(0)],
        )
        .expect("finite Backward Euler candidate");

        context
            .try_set_integration_coefficients(IntegrationCoefficients {
                active: true,
                derivative_scale: 4.0,
                previous_value_scale: 4.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 1.0,
            })
            .expect("valid trapezoidal rule");
        context
            .advance_state()
            .expect("coefficient change discarded the stale candidate");
        assert_eq!(context.laplace_filters[0].checkpoint().state, vec![0.25]);
    }

    #[test]
    fn transition_derivative_vm_is_branch_exact_and_preserves_primal_candidate() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_transition_filters(1);
        context.transition_filters[0]
            .eval_operating_point(1.0, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        context.transition_filters[0].promote_operating_point_candidate();
        context.time = 1.0;
        let accepted = context.transition_filters[0].checkpoint();

        let direct_derivative = || {
            vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(3.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::TransitionStateDerivative(0),
            ]
        };
        for _ in 0..2 {
            assert_eq!(
                execute_with_context(&mut context, direct_derivative()),
                Ok(3.0)
            );
            assert_eq!(context.transition_filters[0].checkpoint(), accepted);
        }

        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(2.0),
                    Instruction::TransitionState(0),
                ],
            ),
            Ok(1.0)
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(3.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(2.0),
                    Instruction::TransitionStateDerivative(0),
                ],
            ),
            Ok(0.0)
        );
        context
            .advance_state()
            .expect("accept primal candidate after read-only derivative");
        let committed = context.transition_filters[0].checkpoint();
        assert_eq!(committed.input, 2.0);
        assert_eq!(committed.output, 1.0);
        assert!(committed.active.is_some());
    }

    #[test]
    fn laplace_derivative_uses_dc_action_without_active_transient_integration() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context
            .try_set_integration_coefficients(IntegrationCoefficients::inactive())
            .unwrap();
        context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::integrator(1.0)
                .expect("first-order low-pass realization"),
        );

        let derivative = execute_with_context(
            &mut context,
            vec![
                Instruction::PushConst(2.0),
                Instruction::LaplaceStateDerivative(0),
            ],
        )
        .expect("transient operating-point derivative uses DC action");
        assert_eq!(derivative, 2.0);
        assert_eq!(context.laplace_filters[0].checkpoint().state, vec![0.0]);
    }

    #[test]
    fn static_dae_vm_edges_require_settled_state_and_do_not_publish_events() {
        use crate::vm::VerilogAEvaluationMode as Mode;
        let transition = |input, derivative| {
            let mut code = vec![Instruction::PushConst(input)];
            if let Some(derivative) = derivative {
                code.push(Instruction::PushConst(derivative));
            }
            code.extend([
                Instruction::PushConst(1.0),
                Instruction::PushConst(2.0),
                Instruction::PushConst(2.0),
            ]);
            code.push(if derivative.is_some() {
                Instruction::TransitionStateDerivative(0)
            } else {
                Instruction::TransitionState(0)
            });
            code
        };
        let slew = |input, derivative| {
            if let Some(derivative) = derivative {
                vec![
                    Instruction::PushConst(input),
                    Instruction::PushConst(derivative),
                    Instruction::PushConst(0.5),
                    Instruction::PushConst(7.0),
                    Instruction::PushConst(-0.5),
                    Instruction::PushConst(-7.0),
                    Instruction::SlewStateDerivative(0),
                ]
            } else {
                vec![
                    Instruction::PushConst(input),
                    Instruction::PushConst(0.5),
                    Instruction::PushConst(-0.5),
                    Instruction::SlewState(0),
                ]
            }
        };
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.evaluation_mode = Mode::StaticDaeProbe;
        for code in [transition(1.0, None), slew(1.0, None)] {
            assert!(execute_with_context(&mut context, code).is_err());
        }
        assert!(context.transition_filters.is_empty());
        assert!(context.slew_filters.is_empty());
        context.evaluation_mode = Mode::NewtonLimited;
        for code in [transition(0.0, None), slew(0.0, None)] {
            execute_with_context(&mut context, code).unwrap();
        }
        context.advance_state().unwrap();
        context.time = 1.0;
        context.begin_stateful_evaluation();
        for code in [transition(2.0, None), slew(2.0, None)] {
            execute_with_context(&mut context, code).unwrap();
        }
        context.evaluation_mode = Mode::StaticDaeProbe;
        context.begin_stateful_evaluation();
        for accepted in [false, true] {
            if accepted {
                context.advance_state().unwrap();
            }
            let before = format!(
                "{:?} {:?}",
                context.transition_filters, context.slew_filters
            );
            for (code, expected) in [
                (transition(10.0, None), 0.0),
                (transition(10.0, Some(3.0)), 0.0),
                (slew(10.0, None), 0.5),
                (slew(10.0, Some(3.0)), 0.0),
            ] {
                assert_eq!(execute_with_context(&mut context, code).unwrap(), expected);
            }
            for code in [
                transition(f64::NAN, None),
                transition(1.0, Some(f64::NAN)),
                slew(f64::NAN, None),
                slew(1.0, Some(f64::NAN)),
            ] {
                assert!(execute_with_context(&mut context, code).is_err());
            }
            assert_eq!(
                format!(
                    "{:?} {:?}",
                    context.transition_filters, context.slew_filters
                ),
                before
            );
        }
        context.time = 2.0;
        for code in [transition(1.0, None), slew(1.0, None)] {
            assert!(
                execute_with_context(&mut context, code)
                    .unwrap_err()
                    .to_string()
                    .contains("settled")
            );
        }
    }

    #[test]
    fn static_dae_vm_delay_reads_retained_samples_and_variable_delay_action() {
        use crate::vm::VerilogAEvaluationMode as Mode;
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.delay_buffers.resize_with(2, Default::default);
        for (time, input) in [(0.0, 1.0), (1.0, 5.0), (2.0, 9.0)] {
            context.time = time;
            context.evaluation_mode = Mode::NewtonLimited;
            context.begin_stateful_evaluation();
            for index in [0, 1] {
                let mut code = vec![Instruction::PushConst(input), Instruction::PushConst(0.25)];
                if index == 0 {
                    code.push(Instruction::AbsDelayState(0));
                } else {
                    code.extend([
                        Instruction::PushConst(0.5),
                        Instruction::AbsDelayStateMax(1),
                    ]);
                }
                execute_with_context(&mut context, code).unwrap();
            }
            context.evaluation_mode = Mode::StaticDaeProbe;
            context.begin_stateful_evaluation();
            for accepted in [false, true] {
                if accepted {
                    for buffer in &mut context.delay_buffers {
                        buffer.commit().unwrap();
                    }
                }
                let before = format!("{:?}", context.delay_buffers);
                // Even a definition waiting for its first acceptance is frozen
                // for observation. A changed fixed td or maxdelay cannot replace it.
                let fixed = execute_with_context(
                    &mut context,
                    vec![
                        Instruction::PushConst(20.0),
                        Instruction::PushConst(0.75),
                        Instruction::AbsDelayState(0),
                    ],
                )
                .unwrap();
                assert_eq!(fixed, if time == 0.0 { 1.0 } else { input - 1.0 });
                for delay in [0.125, 0.5, 0.75] {
                    let value = execute_with_context(
                        &mut context,
                        vec![
                            Instruction::PushConst(20.0),
                            Instruction::PushConst(delay),
                            Instruction::PushConst(0.01),
                            Instruction::AbsDelayStateMax(1),
                        ],
                    )
                    .unwrap();
                    let expected = if time == 0.0 {
                        1.0
                    } else {
                        input - 4.0 * delay.min(0.5)
                    };
                    assert_eq!(value, expected);
                    let derivative = execute_with_context(
                        &mut context,
                        vec![
                            Instruction::PushConst(20.0),
                            Instruction::PushConst(1.0),
                            Instruction::PushConst(delay),
                            Instruction::PushConst(2.0),
                            Instruction::PushConst(0.01),
                            Instruction::AbsDelayStateDerivativeMax(1),
                        ],
                    )
                    .unwrap();
                    assert_eq!(
                        derivative,
                        if time > 0.0 && delay < 0.5 { -8.0 } else { 0.0 }
                    );
                }
                assert!(
                    execute_with_context(
                        &mut context,
                        vec![
                            Instruction::PushConst(f64::NAN),
                            Instruction::PushConst(0.25),
                            Instruction::AbsDelayState(0),
                        ]
                    )
                    .is_err()
                );
                assert!(
                    execute_with_context(
                        &mut context,
                        vec![
                            Instruction::PushConst(1.0),
                            Instruction::PushConst(-1.0),
                            Instruction::PushConst(0.5),
                            Instruction::AbsDelayStateMax(1),
                        ]
                    )
                    .is_err()
                );
                assert_eq!(format!("{:?}", context.delay_buffers), before);
            }
        }
        context.time = 3.0;
        assert!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.25),
                    Instruction::AbsDelayState(0),
                ]
            )
            .unwrap_err()
            .to_string()
            .contains("settled absdelay sample")
        );
    }

    #[test]
    fn static_dae_vm_zi_observations_do_not_freeze_or_resample() {
        use crate::vm::VerilogAEvaluationMode as Mode;
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.evaluation_mode = Mode::StaticDaeProbe;
        context
            .zi_filters
            .push(crate::zfilter::ZiFilter::unfrozen_placeholder(1, 1).unwrap());
        let layout = crate::codegen::ZiRuntimeLayout::unit_coefficients(0);
        let before = format!("{:?}", context.zi_filters);
        let mut operands = [1.0, 1.0, 1.0, 0.5, 2.0, 0.0];
        assert_eq!(
            execute_zi_state(&mut context, layout, &operands).unwrap(),
            0.0
        );
        assert_eq!(
            execute_zi_state_derivative(&mut context, layout, &operands).unwrap(),
            0.0
        );
        assert_eq!(format!("{:?}", context.zi_filters), before);
        assert!(!context.zi_filters[0].definition_is_frozen());
        operands[3] = 0.0;
        context.evaluation_mode = Mode::NewtonLimited;
        assert_eq!(
            execute_zi_state(&mut context, layout, &operands).unwrap(),
            2.0
        );
        context.evaluation_mode = Mode::StaticDaeProbe;
        operands[4] = 9.0;
        for time in [0.0, 0.5] {
            context.time = time;
            let before = format!("{:?}", context.zi_filters);
            for _ in 0..2 {
                assert_eq!(
                    execute_zi_state(&mut context, layout, &operands).unwrap(),
                    2.0
                );
                assert_eq!(
                    execute_zi_state_derivative(&mut context, layout, &operands).unwrap(),
                    0.0
                );
            }
            for (index, invalid) in [(4, f64::NAN), (5, -1.0)] {
                let mut bad = operands;
                bad[index] = invalid;
                assert!(execute_zi_state(&mut context, layout, &bad).is_err());
                assert!(execute_zi_state_derivative(&mut context, layout, &bad).is_err());
            }
            assert_eq!(format!("{:?}", context.zi_filters), before);
            if time == 0.0 {
                context.zi_filters[0].commit(0.0).unwrap();
            }
        }
        context.time = 1.0;
        let before = format!("{:?}", context.zi_filters);
        assert!(
            execute_zi_state(&mut context, layout, &operands)
                .unwrap_err()
                .to_string()
                .contains("settled Zi sample")
        );
        assert_eq!(format!("{:?}", context.zi_filters), before);
        context.evaluation_mode = Mode::NewtonLimited;
        operands[4] = 3.0;
        assert_eq!(
            execute_zi_state(&mut context, layout, &operands).unwrap(),
            3.0
        );
        context.evaluation_mode = Mode::StaticDaeProbe;
        operands[4] = 8.0;
        assert_eq!(
            execute_zi_state(&mut context, layout, &operands).unwrap(),
            3.0
        );
    }

    #[test]
    fn static_dae_vm_laplace_retains_state_and_direct_input_action() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.set_timestep(0.5);
        context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::new(vec![vec![-1.0]], vec![1.0], vec![-1.0], 2.0)
                .unwrap(),
        );
        context.begin_stateful_evaluation();
        let dynamic = execute_with_context(
            &mut context,
            vec![Instruction::PushConst(2.0), Instruction::LaplaceState(0)],
        )
        .unwrap();
        assert!((dynamic - 10.0 / 3.0).abs() < 1e-12);
        context.evaluation_mode = crate::vm::VerilogAEvaluationMode::StaticDaeProbe;
        context.begin_stateful_evaluation();
        // The retained state is 2/3; a changed input affects only D*u.
        // Commit once between observations to exercise accepted-state fallback.
        for accepted in [false, true] {
            if accepted {
                context.laplace_filters[0].commit();
            }
            let before = format!("{:?}", context.laplace_filters);
            for _ in 0..2 {
                let value = execute_with_context(
                    &mut context,
                    vec![Instruction::PushConst(3.0), Instruction::LaplaceState(0)],
                )
                .unwrap();
                assert!((value - 16.0 / 3.0).abs() < 1e-12);
                assert_eq!(
                    execute_with_context(
                        &mut context,
                        vec![
                            Instruction::PushConst(3.0),
                            Instruction::LaplaceStateDerivative(0),
                        ]
                    )
                    .unwrap(),
                    6.0
                );
            }
            for instruction in [
                Instruction::LaplaceState(0),
                Instruction::LaplaceStateDerivative(0),
            ] {
                assert!(
                    execute_with_context(
                        &mut context,
                        vec![Instruction::PushConst(f64::NAN), instruction,]
                    )
                    .is_err()
                );
            }
            assert_eq!(format!("{:?}", context.laplace_filters), before);
        }
        // A stateless realization still has its full direct action.
        context
            .laplace_filters
            .push(crate::laplace::StateSpaceFilter::new(vec![], vec![], vec![], 3.0).unwrap());
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(4.0), Instruction::LaplaceState(1),]
            )
            .unwrap(),
            12.0
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(2.0),
                    Instruction::LaplaceStateDerivative(1),
                ]
            )
            .unwrap(),
            6.0
        );
    }

    #[test]
    fn static_dae_vm_event_guards_are_checked_without_detector_or_timer_changes() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.analysis_initial_step = true;
        context.analysis_final_step = true;
        context.time = 0.5;
        context.set_timestep(0.5);
        context.evaluation_mode = crate::vm::VerilogAEvaluationMode::StaticDaeProbe;
        context.begin_stateful_evaluation();
        let before = format!("{context:?}");
        for instructions in [
            vec![Instruction::Analysis(7)],
            vec![Instruction::Analysis(8)],
            vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::CrossState(0),
            ],
            vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::AboveState(0),
            ],
            vec![
                Instruction::PushConst(0.5),
                Instruction::PushConst(0.5),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::TimerState(0),
            ],
        ] {
            assert_eq!(
                execute_with_context(&mut context, instructions).unwrap(),
                0.0
            );
            assert_eq!(format!("{context:?}"), before);
        }
        assert_eq!(
            execute_with_context(&mut context, vec![Instruction::Analysis(2)]).unwrap(),
            1.0
        );
        assert!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(-1.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::AboveState(0),
                ]
            )
            .is_err(),
            "static observation still validates authored event tolerances"
        );
    }

    #[test]
    fn integration_jacobians_freeze_at_small_signal_points() {
        use rspice_veriloga_runtime::AnalogAnalysisPhase;
        let mut context = VmContext::with_states(0, 1);
        context.set_integration_coefficients(IntegrationCoefficients::backward_euler(0.5).unwrap());
        for analysis in [0, 1, 2, 3] {
            for phase in [
                AnalogAnalysisPhase::Point,
                AnalogAnalysisPhase::Equilibrium,
                AnalogAnalysisPhase::Nodeset,
            ] {
                context.analysis_type = analysis;
                context.analysis_phase = phase;
                let integrates = !matches!(analysis, 1 | 3) || phase.is_equilibrium();
                let before = format!("{context:?}");
                let (instruction, active_gain) = (Instruction::IdtJacobian, 1.0);
                assert_eq!(
                    execute_with_context(
                        &mut context,
                        vec![Instruction::PushConst(2.0), instruction],
                    )
                    .unwrap(),
                    if integrates { active_gain } else { 0.0 },
                    "analysis {analysis}, phase {phase:?}",
                );
                assert_eq!(format!("{context:?}"), before);
            }
        }
    }

    #[test]
    fn static_dae_vm_operators_preserve_candidate_and_accepted_integrals() {
        let mut context = VmContext::with_states(0, 3);
        context.analysis_type = 2;
        context.set_integration_coefficients(IntegrationCoefficients::backward_euler(0.5).unwrap());
        context.state_initialized = vec![true, true, false];
        context.state_values_prev = vec![3.0, 5.0, 0.0];
        context.state_values = vec![9.0, 7.0, 0.75];
        context.state_candidate_valid = vec![1, 0, 1];
        context.evaluation_mode = crate::vm::VerilogAEvaluationMode::StaticDaeProbe;
        context.begin_stateful_evaluation();
        let before = format!("{context:?}");
        for (instructions, expected) in [
            (
                vec![Instruction::PushConst(99.0), Instruction::DdtState(0)],
                0.0,
            ),
            (
                vec![Instruction::PushConst(2.0), Instruction::IdtJacobian],
                0.0,
            ),
            (
                vec![
                    Instruction::PushConst(99.0),
                    Instruction::PushConst(1.0),
                    Instruction::IdtState(0),
                ],
                9.0,
            ),
            (
                vec![
                    Instruction::PushConst(99.0),
                    Instruction::PushConst(1.0),
                    Instruction::IdtState(1),
                ],
                5.0,
            ),
            (
                vec![
                    Instruction::PushConst(99.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::IdtModState(2),
                ],
                0.75,
            ),
        ] {
            assert_eq!(
                execute_with_context(&mut context, instructions).unwrap(),
                expected
            );
            assert_eq!(format!("{context:?}"), before);
        }
        for operator in [Instruction::DdtState(0), Instruction::IdtState(0)] {
            let mut instructions = vec![Instruction::PushConst(f64::INFINITY)];
            if matches!(operator, Instruction::IdtState(_)) {
                instructions.push(Instruction::PushConst(1.0));
            }
            instructions.push(operator);
            assert!(execute_with_context(&mut context, instructions).is_err());
            assert_eq!(context.state_values, vec![9.0, 7.0, 0.75]);
            assert_eq!(context.state_candidate_valid, vec![1, 0, 1]);
        }
    }

    #[test]
    fn integration_initialization_is_published_only_when_the_candidate_is_accepted() {
        let mut context = VmContext::with_states(0, 3);
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(0.5).expect("a representable interval"),
            )
            .unwrap();

        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(4.0), Instruction::DdtState(0)],
            )
            .unwrap(),
            0.0
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(10.0),
                    Instruction::IdtState(1),
                ],
            )
            .unwrap(),
            11.0
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::IdtModState(2),
                ],
            )
            .unwrap(),
            0.0
        );
        assert_eq!(context.state_initialized, vec![false; 3]);
        assert_eq!(context.state_candidate_valid, vec![1; 3]);
        assert!(
            context
                .accepted_checkpoint()
                .expect_err("a speculative integration candidate must block checkpoint capture")
                .to_string()
                .contains("in-flight Newton candidate")
        );

        context.begin_stateful_evaluation();
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(7.0), Instruction::DdtState(0)],
            )
            .unwrap(),
            0.0
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(4.0),
                    Instruction::PushConst(20.0),
                    Instruction::IdtState(1),
                ],
            )
            .unwrap(),
            22.0
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.25),
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(0.0),
                    Instruction::IdtModState(2),
                ],
            )
            .unwrap(),
            0.75
        );
        assert_eq!(context.state_initialized, vec![false; 3]);

        context.advance_state().unwrap();
        assert_eq!(context.state_initialized, vec![true; 3]);
        assert_eq!(context.state_candidate_valid, vec![2; 3]);
        assert_eq!(context.state_values_prev, vec![7.0, 22.0, 0.75]);
    }

    #[test]
    fn acceptance_leaves_unexecuted_integration_slots_unchanged() {
        let mut context = VmContext::with_states(0, 2);
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(1.0).expect("a representable interval"),
            )
            .unwrap();
        context.state_values_prev = vec![1.0, 2.0];
        context.state_values_older = vec![0.5, 1.5];
        context.state_derivatives_prev = vec![0.25, 0.75];
        context.state_initialized = vec![true, true];
        context.state_candidate_valid = vec![2, 2];

        context.begin_stateful_evaluation();
        execute_with_context(
            &mut context,
            vec![Instruction::PushConst(3.0), Instruction::DdtState(0)],
        )
        .unwrap();
        context.advance_state().unwrap();

        assert_eq!(context.state_values_prev, vec![3.0, 2.0]);
        assert_eq!(context.state_values_older, vec![1.0, 1.5]);
        assert_eq!(context.state_derivatives_prev[1], 0.75);
    }

    #[test]
    fn skipped_retry_discards_a_failed_nonfinite_integration_candidate() {
        let mut context = VmContext::with_states(0, 1);
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(1.0).expect("a representable interval"),
            )
            .unwrap();
        context.state_values[0] = 4.0;
        context.state_values_prev[0] = 4.0;
        context.state_values_older[0] = 3.0;
        context.state_derivatives[0] = 2.0;
        context.state_derivatives_prev[0] = 2.0;
        context.state_initialized[0] = true;

        context.begin_stateful_evaluation();
        assert!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(f64::NAN), Instruction::DdtState(0)],
            )
            .is_err()
        );
        assert!(context.validate_advance_state().is_err());

        context.begin_stateful_evaluation();
        context
            .advance_state()
            .expect("a clean retry that skips the operator must accept");
        assert_eq!(context.state_values[0].to_bits(), 4.0_f64.to_bits());
        assert_eq!(context.state_derivatives[0].to_bits(), 2.0_f64.to_bits());
        assert_eq!(context.state_values_prev[0].to_bits(), 4.0_f64.to_bits());
        assert_eq!(context.state_values_older[0].to_bits(), 3.0_f64.to_bits());
        assert!(context.accepted_checkpoint().is_ok());
    }

    /// A static solve stamps nothing for a `ddt`, so a charge that is not
    /// finite at the operating point does not fail it, as in ngspice and
    /// Xyce, which load no charge outside transient. Nothing accepted there
    /// seeds a transient's history, and the transient's step still refuses
    /// the charge.
    #[test]
    fn nonfinite_operating_point_charge_stamps_nothing_and_is_not_promoted_to_transient_history() {
        let mut context = VmContext::with_states(0, 1);

        assert_eq!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(f64::NAN), Instruction::DdtState(0)],
            )
            .expect("a static solve does not refuse a non-finite charge")
            .to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(f64::INFINITY),
                    Instruction::PushConst(f64::NAN),
                    Instruction::DdtDerivativeState(0),
                ],
            )
            .expect("nor its derivative")
            .to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            context.state_candidate_valid,
            vec![super::INTEGRATION_CANDIDATE_NONE]
        );
        context
            .validate_advance_state()
            .expect("the operating point accepts");

        context.set_integration_coefficients(
            IntegrationCoefficients::backward_euler(1.0).expect("a representable interval"),
        );
        assert!(!context.state_initialized[0]);
        assert_eq!(context.state_values[0].to_bits(), 0.0_f64.to_bits());
        assert_eq!(context.state_values_prev[0].to_bits(), 0.0_f64.to_bits());
        assert_eq!(context.state_derivatives[0].to_bits(), 0.0_f64.to_bits());

        context.begin_stateful_evaluation();
        assert!(
            execute_with_context(
                &mut context,
                vec![Instruction::PushConst(f64::NAN), Instruction::DdtState(0)],
            )
            .is_err(),
            "a transient step refuses the charge"
        );
    }

    #[test]
    fn dynamic_limiter_allocation_keeps_every_state_pool_structurally_aligned() {
        let mut context = VmContext::default();
        assert_eq!(
            execute_with_context(
                &mut context,
                vec![
                    Instruction::PushConst(5.0),
                    Instruction::PushConst(1.0),
                    Instruction::LimitState(2),
                ],
            )
            .unwrap()
            .to_bits(),
            5.0_f64.to_bits()
        );

        assert_eq!(context.state_values.len(), 3);
        assert_eq!(context.state_values_prev.len(), 3);
        assert_eq!(context.state_values_older.len(), 3);
        assert_eq!(context.state_derivatives.len(), 3);
        assert_eq!(context.state_derivatives_prev.len(), 3);
        assert_eq!(context.state_initialized.len(), 3);
        assert_eq!(
            context.state_candidate_valid,
            vec![0, 0, super::super::context::LIMITER_HISTORY_UNINITIALIZED]
        );
        context.advance_state().unwrap();
        assert_eq!(context.state_values[2].to_bits(), 5.0_f64.to_bits());
    }

    #[test]
    fn default_limiter_rejects_invalid_operands_without_publishing_history() {
        let mut context = VmContext::default();
        let evaluate = |context: &mut VmContext, proposed, step| {
            execute_with_context(
                context,
                vec![
                    Instruction::PushConst(proposed),
                    Instruction::PushConst(step),
                    Instruction::LimitState(0),
                ],
            )
        };
        assert_eq!(evaluate(&mut context, 0.0, 0.25).unwrap(), 0.0);
        context.begin_stateful_evaluation();
        for (proposed, step) in [
            (1.0, -1.0),
            (1.0, f64::NAN),
            (1.0, f64::INFINITY),
            (f64::INFINITY, 0.25),
            (f64::NAN, 0.25),
        ] {
            assert!(matches!(
                evaluate(&mut context, proposed, step),
                Err(VmError::InvalidNumericResult(_))
            ));
            assert_eq!(context.state_values[0], 0.0);
            assert_eq!(context.limiter_active, 0);
        }
        assert_eq!(evaluate(&mut context, 1.0, 0.25).unwrap(), 0.25);
        assert_eq!(context.limiter_active, 1);
        context.evaluation_mode = crate::vm::VerilogAEvaluationMode::StaticProbe;
        assert_eq!(evaluate(&mut context, 1.0, -1.0).unwrap(), 1.0);
        assert_eq!(context.state_values[0], 0.25);
        assert_eq!(context.limiter_active, 1);
    }
}
