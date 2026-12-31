//! Primary-module implementation of the versioned helper capabilities.

use crate::codegen::Instruction;
use crate::integer_runtime::{IntegerRuntimeError, integer_binary, real_to_integer};
use crate::jit::expr::{
    BinaryMathOp, ExtremumOp, IntegerBinaryOp, UnaryMathOp, constant_binary_math,
    constant_dynamic_variable_slot, constant_extremum, constant_unary_math,
    runtime_integer_operation,
};
use crate::vm::{Vm, VmContext, execute_zi_state, execute_zi_state_derivative};

#[cfg(target_arch = "wasm32")]
use std::cell::{Cell, RefCell};

#[cfg(target_arch = "wasm32")]
use super::abi::{
    WASM_JIT_FRAME_MAGIC, WASM_JIT_MAX_EVAL_FRAME_BYTES, WASM_JIT_SLICE_OPERANDS_OFFSET,
    WASM_JIT_STATUS_ABI_MISMATCH, WASM_JIT_STATUS_RUNTIME_ERROR, WasmJitEvalFrame,
};
use super::abi::{WASM_JIT_MAX_SLICE_OPERANDS, decode_zi_layout_descriptor};
#[cfg(target_arch = "wasm32")]
use super::{WASM_JIT_ABI_VERSION, WASM_JIT_EVAL_FRAME_BYTES};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum HelperError {
    InvalidOpcode,
    InvalidDynamicIndex,
    InvalidIntegerOperation(IntegerRuntimeError),
    InvalidOperandLayout,
    InvalidDerivative(&'static str),
    InvalidDiscreteValue(&'static str),
    StatefulRuntimeUnavailable,
    StatefulRuntimeFailed,
}

/// Owned runtime state used while a generated secondary module is active.
///
/// Ownership is moved into the dispatch registry before JavaScript invokes a
/// secondary module. Consequently a re-entrant helper call never aliases an
/// outstanding Rust borrow of the simulator state.
#[derive(Debug)]
pub struct WasmJitRuntimeSession {
    context: VmContext,
    scratch_stack: Vec<f64>,
    last_error: Option<String>,
    /// The model's own operation that had no result, as every route words it.
    #[cfg(target_arch = "wasm32")]
    refusal: Option<crate::vm::VmError>,
}

impl WasmJitRuntimeSession {
    pub fn new(context: VmContext) -> Self {
        Self {
            context,
            scratch_stack: Vec::with_capacity(8),
            last_error: None,
            #[cfg(target_arch = "wasm32")]
            refusal: None,
        }
    }

    pub fn context(&self) -> &VmContext {
        &self.context
    }

    /// Leave the caller with an empty context until synchronous dispatch
    /// returns. A nested attempt gets separate storage, so refusing it cannot
    /// disturb the active session. No TLS borrow crosses the dispatch.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn checkout(context: &mut VmContext) -> Self {
        let mut session = IDLE_RUNTIME_SESSION.take().unwrap_or_else(|| Self {
            context: VmContext::default(),
            scratch_stack: Vec::new(),
            last_error: None,
            refusal: None,
        });
        std::mem::swap(&mut session.context, context);
        session
    }

    /// Only an empty context and stack capacity survive between calls.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn release(mut self, context: &mut VmContext) {
        std::mem::swap(&mut self.context, context);
        self.scratch_stack.clear();
        self.last_error = None;
        self.refusal = None;
        IDLE_RUNTIME_SESSION.set(Some(self));
    }

    #[cfg(test)]
    pub fn context_mut(&mut self) -> &mut VmContext {
        &mut self.context
    }

    pub fn into_context(self) -> VmContext {
        self.context
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.last_error.take()
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn take_refusal(&mut self) -> Option<crate::vm::VmError> {
        self.refusal.take()
    }

    fn fail(&mut self, detail: impl Into<String>) -> HelperError {
        self.context.invalidate_task_candidate();
        if self.last_error.is_none() {
            self.last_error = Some(detail.into());
        }
        HelperError::StatefulRuntimeFailed
    }

    fn execute_instruction(
        &mut self,
        instruction: Instruction,
        operands: &[f64],
    ) -> Result<f64, HelperError> {
        self.scratch_stack.clear();
        self.scratch_stack.extend_from_slice(operands);
        let mut vm = Vm {
            context: &mut self.context,
            stack: std::mem::take(&mut self.scratch_stack),
            locals: Vec::new(),
        };
        let result = vm
            .execute_instruction(&instruction)
            .map_err(|error| error.to_string());
        let value = match result {
            Ok(()) if vm.stack.len() == 1 => Ok(vm.stack[0]),
            Ok(()) => Err(format!(
                "WASM JIT helper {:?} produced {} stack values; expected one",
                instruction,
                vm.stack.len()
            )),
            Err(error) => Err(format!("WASM JIT helper {instruction:?} failed: {error}")),
        };
        self.scratch_stack = vm.stack;
        value.map_err(|detail| self.fail(detail))
    }
}

pub(super) fn evaluate_helper(
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operands: [f64; 5],
    variables: &[f64],
) -> Result<f64, HelperError> {
    evaluate_helper_with_session(opcode, aux0, aux1, aux2, operands, variables, None)
}

pub(super) fn evaluate_helper_with_session(
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operands: [f64; 5],
    variables: &[f64],
    session: Option<&mut WasmJitRuntimeSession>,
) -> Result<f64, HelperError> {
    match opcode {
        466 => {
            let session = session.ok_or(HelperError::StatefulRuntimeUnavailable)?;
            Ok(session
                .context
                .system_function_output(aux0 as u32, aux1 as u32, operands[0]))
        }
        463 => {
            let session = session.ok_or(HelperError::StatefulRuntimeUnavailable)?;
            let slot = operands[1];
            if !slot.is_finite()
                || slot.fract() != 0.0
                || slot < 0.0
                || slot >= variables.len() as f64
            {
                return Err(session.fail("analog occurrence slot is invalid"));
            }
            let source = crate::analog_occurrences::AnalogOccurrenceSource::from_operands(
                operands[2],
                operands[3],
            )
            .map_err(|error| session.fail(error.to_string()))?;
            session
                .context
                .record_analog_occurrence(slot as usize, operands[0], source)
                .map_err(|error| session.fail(error.to_string()))?;
            Ok(operands[0])
        }
        460..=462 => {
            let session = session.ok_or(HelperError::StatefulRuntimeUnavailable)?;
            if opcode == 460 {
                return Ok(f64::from(session.context.record_task_effects));
            }
            if !session.context.record_task_effects {
                return Ok(0.0);
            }
            if opcode == 461 {
                return if operands[0].is_finite() {
                    Ok(operands[0])
                } else {
                    Err(session.fail("analog task guard is not finite"))
                };
            }
            let time = session.context.time;
            session
                .context
                .analog_effect_journal()
                .record_finish(aux0 as u32, time, operands[0])
                .map(|()| 0.0)
                .map_err(|error| {
                    session.fail(format!("$finish diagnostic level {}: {error}", operands[0]))
                })
        }
        1 => {
            let slot = dynamic_slot(aux0, aux1, aux2, operands[0], variables.len())?;
            variables
                .get(slot)
                .copied()
                .ok_or(HelperError::InvalidDynamicIndex)
        }
        // Assignment kernels request an absolute variable-array index. The
        // generated caller performs the store only after this helper succeeds.
        2 => dynamic_slot(aux0, aux1, aux2, operands[0], variables.len()).map(|slot| slot as f64),
        3 => dynamic_slot(0, aux1, aux2, operands[0], aux1 as usize).map(|slot| slot as f64),
        10..=11 => Ok(constant_extremum(
            extremum(opcode - 10)?,
            operands[0],
            operands[1],
        )),
        12..=13 => Ok(constant_extremum(
            extremum(opcode - 12)?,
            operands[0],
            f64::from_bits(aux2 as u64),
        )),
        14..=15 => Ok(constant_extremum(
            extremum(opcode - 14)?,
            f64::from_bits(aux2 as u64),
            operands[0],
        )),
        100..=120 => Ok(constant_unary_math(unary(opcode - 100)?, operands[0])),
        200..=205 => Ok(constant_binary_math(
            binary(opcode - 200)?,
            operands[0],
            operands[1],
        )),
        250 => Ok(rspice_veriloga_runtime::arithmetic::product_ratio(
            operands[0],
            operands[1],
            operands[2],
            operands[3],
        )),
        251 => {
            let count = usize::try_from(aux0)
                .ok()
                .and_then(|n| n.checked_mul(2))
                .and_then(|n| n.checked_add(1))
                .filter(|&n| n <= operands.len())
                .ok_or(HelperError::InvalidOperandLayout)?;
            evaluate_sum_products_div(aux0, aux1, aux2, &operands[..count])
        }
        253 => {
            let value =
                crate::jit::tangent_products::compare(aux0 as usize, operands[0], operands[1])
                    .ok_or(HelperError::InvalidOperandLayout)?;
            if let Some(runtime) = session
                && let Some(tape) = runtime.context.small_signal_tape.as_deref_mut()
            {
                return Ok(tape.readback(value));
            }
            Ok(value)
        }
        341 => rspice_veriloga_runtime::checked_discrete_value(operands[0], operands[1])
            .map_err(HelperError::InvalidDiscreteValue),
        340 => {
            let value = rspice_veriloga_runtime::checked_derivative_value(operands[0], operands[1])
                .map_err(HelperError::InvalidDerivative)?;
            if aux0 == 0
                && let Some(runtime) = session
                && let Some(tape) = runtime.context.small_signal_tape.as_deref_mut()
            {
                return Ok(tape.readback(value));
            }
            Ok(value)
        }
        300 => real_to_integer(operands[0])
            .map(f64::from)
            .map_err(HelperError::InvalidIntegerOperation),
        301..=305 => integer(integer_op(opcode - 301)?, operands[0], operands[1]),
        310..=314 => integer(integer_op(opcode - 310)?, operands[0], f64::from(aux0)),
        320..=324 => integer(integer_op(opcode - 320)?, operands[0], aux2 as f64),
        330..=335 => integer(integer_op(opcode - 330 + 5)?, operands[0], operands[1]),
        // Noise source expressions contribute only to the separately emitted
        // noise PSD/exponent entries. Their large-signal value is exactly
        // zero in the bytecode, x64, and AArch64 runtimes.
        430..=431 => Ok(0.0),
        400..=65_535 => evaluate_stateful_helper(
            opcode,
            aux0,
            aux1,
            aux2,
            operands,
            session.ok_or(HelperError::StatefulRuntimeUnavailable)?,
        ),
        _ => Err(HelperError::InvalidOpcode),
    }
}

fn evaluate_stateful_helper(
    opcode: i32,
    aux0: i32,
    _aux1: i32,
    _aux2: i64,
    operands: [f64; 5],
    session: &mut WasmJitRuntimeSession,
) -> Result<f64, HelperError> {
    if matches!(opcode, 405 | 421 | 429 | 445 | 481 | 485) {
        return Err(session.fail(
            "WASM JIT variable-arity operation reached the five-operand scalar helper; the slice helper is required",
        ));
    }
    let index = u32::try_from(aux0)
        .ok()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| session.fail("WASM JIT stateful helper has a negative slot index"))?;
    let instruction = match opcode {
        470 | 471 => {
            let parameter = rspice_veriloga_runtime::SimulationParameter::ALL
                .get(index)
                .copied()
                .ok_or_else(|| session.fail("invalid simulation parameter descriptor"))?;
            (
                if opcode == 470 {
                    Instruction::PushSimParamValue(parameter)
                } else {
                    Instruction::PushSimParamPresent(parameter)
                },
                0,
            )
        }
        400 => {
            require_slot(
                session,
                index,
                session.context.lookup_tables.len(),
                "lookup table",
            )?;
            (Instruction::TableLookup(index), 1)
        }
        402..=404 => {
            require_slot(
                session,
                index,
                session.context.lookup_tables.len(),
                "lookup table derivative action",
            )?;
            use crate::codegen::TableDerivative;
            let instruction = match opcode {
                403 => Instruction::TableHigherDerivativeApply(index, TableDerivative::Second),
                404 => Instruction::TableHigherDerivativeApply(index, TableDerivative::Third),
                _ => Instruction::TableDerivativeApply(index),
            };
            (instruction, 2)
        }
        410 => {
            if !session.context.evaluation_mode.limiting_enabled() {
                return Ok(operands[0]);
            }
            require_limit_state(session, index)?;
            (Instruction::LimitState(index), 2)
        }
        411 => return limiter_previous(session, index, operands[0]),
        412 => return limiter_store(session, index, operands[0], operands[1]),
        420 => {
            require_slot(
                session,
                index,
                session.context.laplace_filters.len(),
                "Laplace filter",
            )?;
            (Instruction::LaplaceState(index), 1)
        }
        432 => {
            require_slot(
                session,
                index,
                session.context.laplace_filters.len(),
                "Laplace derivative filter",
            )?;
            (Instruction::LaplaceStateDerivative(index), 1)
        }
        422 => (Instruction::TimerState(index), 4),
        423 => {
            require_slot(
                session,
                index,
                session.context.transition_filters.len(),
                "transition filter",
            )?;
            (Instruction::TransitionState(index), 4)
        }
        446 => {
            require_slot(
                session,
                index,
                session.context.transition_filters.len(),
                "transition derivative filter",
            )?;
            (Instruction::TransitionStateDerivative(index), 5)
        }
        424 => {
            require_slot(
                session,
                index,
                session.context.slew_filters.len(),
                "slew filter",
            )?;
            (Instruction::SlewState(index), 3)
        }
        425 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay buffer",
            )?;
            (Instruction::AbsDelayState(index), 2)
        }
        447 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay buffer",
            )?;
            (Instruction::AbsDelayStateMax(index), 3)
        }
        448 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay derivative buffer",
            )?;
            (Instruction::AbsDelayStateDerivative(index), 4)
        }
        449 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay derivative buffer",
            )?;
            (Instruction::AbsDelayStateDerivativeMax(index), 5)
        }
        483 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay derivative buffer",
            )?;
            (Instruction::AbsDelayStateMixedDerivative(index), 4)
        }
        484 => {
            require_slot(
                session,
                index,
                session.context.delay_buffers.len(),
                "delay derivative buffer",
            )?;
            (Instruction::AbsDelayStateMixedDerivativeMax(index), 5)
        }
        426 => {
            require_slot(
                session,
                index,
                session.context.cross_detectors.len(),
                "cross detector",
            )?;
            (Instruction::CrossState(index), 5)
        }
        427 => {
            require_slot(
                session,
                index,
                session.context.cross_detectors.len(),
                "above detector",
            )?;
            (Instruction::AboveState(index), 4)
        }
        428 => {
            require_slot(
                session,
                index,
                session.context.cross_detectors.len(),
                "last-crossing detector",
            )?;
            (Instruction::LastCrossingState(index), 2)
        }
        440 => {
            require_integration_state(session, index)?;
            (Instruction::DdtState(index), 1)
        }
        // 441 was the ddt companion Jacobian; the opcode is retired, not reused.
        482 => {
            require_integration_state(session, index)?;
            (Instruction::DdtDerivativeState(index), 2)
        }
        442 => {
            require_integration_state(session, index)?;
            (Instruction::IdtState(index), 2)
        }
        443 => (Instruction::IdtJacobian, 1),
        444 => {
            require_integration_state(session, index)?;
            (Instruction::IdtModState(index), 4)
        }
        480 => {
            require_integration_state(session, index)?;
            (Instruction::IdtDerivativeState(index), 3)
        }
        _ => return Err(HelperError::InvalidOpcode),
    };
    let operands = operands.get(..instruction.1).ok_or_else(|| {
        session.fail(format!(
            "WASM JIT scalar helper opcode {opcode} requires {} operands, exceeding its five-lane ABI",
            instruction.1
        ))
    })?;
    session.execute_instruction(instruction.0, operands)
}

pub(super) fn evaluate_sum_products_div(
    terms: i32,
    reserved0: i32,
    reserved1: i64,
    operands: &[f64],
) -> Result<f64, HelperError> {
    let count = usize::try_from(terms)
        .ok()
        .and_then(|n| n.checked_mul(2))
        .and_then(|n| n.checked_add(1));
    if reserved0 != 0
        || reserved1 != 0
        || count != Some(operands.len())
        || operands.len() > WASM_JIT_MAX_SLICE_OPERANDS
    {
        return Err(HelperError::InvalidOperandLayout);
    }
    let (divisor, factors) = operands
        .split_last()
        .ok_or(HelperError::InvalidOperandLayout)?;
    let (pairs, remainder) = factors.as_chunks::<2>();
    debug_assert!(remainder.is_empty());
    Ok(rspice_veriloga_runtime::arithmetic::sum_products_div(
        pairs, *divisor,
    ))
}

/// A framed operator derivative: the operator's own operands, then the column
/// the program differentiates along. The column becomes the context's while
/// the operator's derivative runs on the rest, which records it.
fn evaluate_framed_derivative(
    slot: i32,
    operator: i32,
    reserved: i64,
    operands: &[f64],
    session: &mut WasmJitRuntimeSession,
) -> Result<f64, HelperError> {
    use crate::jit::expr::FramedOperator;
    // The slice carries the slot separately. Only an unadorned operator
    // tag is valid, even when the low bits of a packed slot name a real tag.
    let decoded = usize::try_from(operator)
        .ok()
        .and_then(FramedOperator::unpack);
    let Some((operator, 0)) = decoded.filter(|_| reserved == 0) else {
        return Err(session.fail("WASM JIT framed derivative names no operator"));
    };
    let Some((column, own)) = operands
        .split_last()
        .filter(|(_, own)| own.len() == operator.operands())
    else {
        return Err(session.fail(format!(
            "WASM JIT framed derivative requires {} operands, received {}",
            operator.operands() + 1,
            operands.len()
        )));
    };
    session.context.derivative_column = crate::vm::decode_derivative_column(*column);
    let result = evaluate_own_derivative(slot, operator, own, session);
    session.context.derivative_column = crate::vm::DerivativeColumn::Value;
    result
}

/// The operator's derivative of a framed one, on its own operands.
fn evaluate_own_derivative(
    slot: i32,
    operator: crate::jit::expr::FramedOperator,
    own: &[f64],
    session: &mut WasmJitRuntimeSession,
) -> Result<f64, HelperError> {
    use crate::jit::expr::FramedOperator;
    let opcode = match operator {
        // Six operands, past the scalar helpers' five lanes.
        FramedOperator::IdtMod => {
            let slot = usize::try_from(slot).map_err(|_| {
                session.fail("WASM JIT framed derivative has a negative state slot")
            })?;
            require_integration_state(session, slot)?;
            return session.execute_instruction(Instruction::IdtModDerivativeState(slot), own);
        }
        FramedOperator::Ddt => 482,
        FramedOperator::Idt => 480,
        FramedOperator::Laplace => 432,
        FramedOperator::AbsDelay => 448,
        FramedOperator::AbsDelayMax => 449,
        FramedOperator::AbsDelayMixed => 483,
        FramedOperator::AbsDelayMixedMax => 484,
    };
    let mut scalar = [0.0; 5];
    scalar[..own.len()].copy_from_slice(own);
    evaluate_stateful_helper(opcode, slot, 0, 0, scalar, session)
}

pub(super) fn evaluate_slice_helper_with_session(
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operands: &[f64],
    session: &mut WasmJitRuntimeSession,
) -> Result<f64, HelperError> {
    if operands.len() > WASM_JIT_MAX_SLICE_OPERANDS {
        return Err(session.fail(format!(
            "WASM JIT slice helper received {} operands, exceeding the bounded maximum {}",
            operands.len(),
            WASM_JIT_MAX_SLICE_OPERANDS
        )));
    }
    if opcode == 251 {
        return evaluate_sum_products_div(aux0, aux1, aux2, operands);
    }
    if opcode == 252 {
        let Some(product) = crate::jit::tangent_products::from_count(operands.len()) else {
            return Err(HelperError::InvalidOperandLayout);
        };
        if usize::try_from(aux0).ok() != Some(operands.len()) || aux1 != 0 || aux2 != 0 {
            return Err(HelperError::InvalidOperandLayout);
        }
        if let Some(tape) = session.context.small_signal_tape.as_deref_mut()
            && let Some(seed) = tape.product(product, operands)
        {
            return Ok(seed);
        }
        return Ok(product.evaluate(operands));
    }
    if opcode == 405 {
        let (Ok(slot), Ok(dimensions), Ok(orders)) = (
            usize::try_from(aux0),
            u8::try_from(aux1),
            u32::try_from(aux2),
        ) else {
            return Err(session.fail("invalid table grid descriptor"));
        };
        if operands.len() != usize::from(dimensions) {
            return Err(session.fail("mismatched table grid input count"));
        }
        require_slot(
            session,
            slot,
            session.context.lookup_tables.len(),
            "table grid",
        )?;
        return session.execute_instruction(
            Instruction::TableGrid {
                slot,
                dimensions,
                orders,
            },
            operands,
        );
    }
    if opcode == 465 {
        return session
            .context
            .call_system_function(aux0 as u32, operands)
            .map_err(|error| session.fail(error));
    }
    if opcode == 464 {
        let kind = u64::try_from(aux1)
            .ok()
            .and_then(rspice_veriloga_runtime::AnalogTaskKind::from_code)
            .ok_or_else(|| session.fail("analog output task descriptor names no task"))?;
        if !session.context.record_task_effects {
            return Ok(0.0);
        }
        let time = session.context.time;
        rspice_veriloga_runtime::queue_file_task(
            session.context.analog_files.as_mut(),
            kind,
            operands,
        );
        return session
            .context
            .analog_effect_journal()
            .record_values(kind, aux0 as u32, time, operands)
            .map(|()| 0.0)
            .map_err(|error| session.fail(format!("{kind:?}: {error}")));
    }
    if opcode == 485 {
        return evaluate_framed_derivative(aux0, aux1, aux2, operands, session);
    }
    if matches!(opcode, 445 | 481) {
        if aux1 != 0 || aux2 != 0 {
            return Err(session.fail(
                "WASM JIT state derivative slice helper received nonzero reserved metadata",
            ));
        }
        if operands.len() != 6 {
            return Err(session.fail(format!(
                "WASM JIT state derivative slice helper requires 6 operands, received {}",
                operands.len()
            )));
        }
        let filter_id = u32::try_from(aux0)
            .ok()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| {
                session.fail("WASM JIT state derivative slice helper has a negative state slot")
            })?;
        let instruction = if opcode == 445 {
            require_slot(
                session,
                filter_id,
                session.context.slew_filters.len(),
                "slew derivative filter",
            )?;
            Instruction::SlewStateDerivative(filter_id)
        } else {
            require_integration_state(session, filter_id)?;
            Instruction::IdtModDerivativeState(filter_id)
        };
        return session.execute_instruction(instruction, operands);
    }

    let storage = match opcode {
        421 => "ZI filter",
        429 => "ZI derivative filter",
        _ => {
            return Err(session.fail(format!(
                "WASM JIT slice helper opcode {opcode} is not allowlisted"
            )));
        }
    };
    if aux2 != 0 {
        return Err(session.fail("WASM JIT Zi slice helper received nonzero reserved metadata"));
    }
    let filter_id = u32::try_from(aux0)
        .ok()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| session.fail("WASM JIT Zi slice helper has a negative state slot"))?;
    let layout = decode_zi_layout_descriptor(filter_id, aux1)
        .ok_or_else(|| session.fail("WASM JIT Zi slice helper received an invalid layout"))?;
    let operand_count = layout
        .validate_operand_budget()
        .map_err(|error| session.fail(format!("WASM JIT Zi layout rejected: {error}")))?;
    if operands.len() != operand_count {
        return Err(session.fail(format!(
            "WASM JIT Zi slice helper layout requires {} operands, received {}",
            operand_count,
            operands.len()
        )));
    }
    require_slot(
        session,
        filter_id,
        session.context.zi_filters.len(),
        storage,
    )?;
    let result = match opcode {
        421 => execute_zi_state(&mut session.context, layout, operands),
        429 => execute_zi_state_derivative(&mut session.context, layout, operands),
        _ => unreachable!(),
    };
    result
        .map_err(|error| format!("WASM JIT helper Zi operation failed: {error}"))
        .map_err(|detail| session.fail(detail))
}

fn require_slot(
    session: &mut WasmJitRuntimeSession,
    index: usize,
    len: usize,
    storage: &str,
) -> Result<(), HelperError> {
    if index < len {
        Ok(())
    } else {
        Err(session.fail(format!(
            "WASM JIT {storage} slot {index} is outside preallocated length {len}"
        )))
    }
}

fn require_limit_state(
    session: &mut WasmJitRuntimeSession,
    index: usize,
) -> Result<(), HelperError> {
    let values_len = session.context.state_values.len();
    let initialized_len = session.context.state_initialized.len();
    if index < values_len
        && index < initialized_len
        && index < session.context.state_candidate_valid.len()
        && index < session.context.state_older_candidate.len()
    {
        Ok(())
    } else {
        Err(session.fail(format!(
            "WASM JIT limiter state {index} is not fully preallocated (value/init lengths {values_len}/{initialized_len})"
        )))
    }
}

fn require_integration_state(
    session: &mut WasmJitRuntimeSession,
    index: usize,
) -> Result<(), HelperError> {
    let context = &session.context;
    let valid = [
        context.state_values.len(),
        context.state_values_prev.len(),
        context.state_values_older.len(),
        context.state_derivatives.len(),
        context.state_derivatives_prev.len(),
        context.state_initialized.len(),
        context.state_candidate_valid.len(),
        context.state_older_candidate.len(),
    ]
    .into_iter()
    .all(|len| index < len);
    if valid {
        Ok(())
    } else {
        Err(session.fail(format!(
            "WASM JIT integration state {index} is not fully preallocated"
        )))
    }
}

fn limiter_previous(
    session: &mut WasmJitRuntimeSession,
    index: usize,
    proposed: f64,
) -> Result<f64, HelperError> {
    if !session.context.evaluation_mode.limiting_enabled() {
        return Ok(proposed);
    }
    require_limit_state(session, index)?;
    session
        .context
        .limiter_previous(index, proposed)
        .map_err(|error| session.fail(error.to_string()))
}

fn limiter_store(
    session: &mut WasmJitRuntimeSession,
    index: usize,
    proposed: f64,
    candidate: f64,
) -> Result<f64, HelperError> {
    if !session.context.evaluation_mode.limiting_enabled() {
        return Ok(proposed);
    }
    require_limit_state(session, index)?;
    if !proposed.is_finite() || !candidate.is_finite() {
        return Err(session.fail("$limit proposed value and candidate must be finite"));
    }
    session.context.publish_limiter(index, proposed, candidate);
    Ok(candidate)
}

fn dynamic_slot(
    base: i32,
    len: i32,
    lower: i64,
    raw_index: f64,
    variables_len: usize,
) -> Result<usize, HelperError> {
    let base = u32::try_from(base)
        .ok()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(HelperError::InvalidDynamicIndex)?;
    let len = u32::try_from(len)
        .ok()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(HelperError::InvalidDynamicIndex)?;
    let slot = constant_dynamic_variable_slot(raw_index, base, len, lower)
        .ok_or(HelperError::InvalidDynamicIndex)?;
    (slot < variables_len)
        .then_some(slot)
        .ok_or(HelperError::InvalidDynamicIndex)
}

fn integer(op: IntegerBinaryOp, lhs: f64, rhs: f64) -> Result<f64, HelperError> {
    integer_binary(runtime_integer_operation(op), lhs, rhs)
        .map_err(HelperError::InvalidIntegerOperation)
}

fn extremum(code: i32) -> Result<ExtremumOp, HelperError> {
    match code {
        0 => Ok(ExtremumOp::Min),
        1 => Ok(ExtremumOp::Max),
        _ => Err(HelperError::InvalidOpcode),
    }
}

fn binary(code: i32) -> Result<BinaryMathOp, HelperError> {
    match code {
        0 => Ok(BinaryMathOp::Pow),
        1 => Ok(BinaryMathOp::Atan2),
        2 => Ok(BinaryMathOp::Hypot),
        3 => Ok(BinaryMathOp::Mod),
        4 => Ok(BinaryMathOp::RemainderQuotient),
        5 => Ok(BinaryMathOp::ExpTail),
        _ => Err(HelperError::InvalidOpcode),
    }
}

fn integer_op(code: i32) -> Result<IntegerBinaryOp, HelperError> {
    match code {
        0 => Ok(IntegerBinaryOp::Shl),
        1 => Ok(IntegerBinaryOp::Shr),
        2 => Ok(IntegerBinaryOp::BitAnd),
        3 => Ok(IntegerBinaryOp::BitOr),
        4 => Ok(IntegerBinaryOp::BitXor),
        5 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Add,
        )),
        6 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Sub,
        )),
        7 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mul,
        )),
        8 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Div,
        )),
        9 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mod,
        )),
        10 => Ok(IntegerBinaryOp::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Pow,
        )),
        _ => Err(HelperError::InvalidOpcode),
    }
}

fn unary(code: i32) -> Result<UnaryMathOp, HelperError> {
    match code {
        0 => Ok(UnaryMathOp::Exp),
        1 => Ok(UnaryMathOp::Log),
        2 => Ok(UnaryMathOp::Log10),
        3 => Ok(UnaryMathOp::Sin),
        4 => Ok(UnaryMathOp::Cos),
        5 => Ok(UnaryMathOp::Tan),
        6 => Ok(UnaryMathOp::Sinh),
        7 => Ok(UnaryMathOp::Cosh),
        8 => Ok(UnaryMathOp::Tanh),
        9 => Ok(UnaryMathOp::Asinh),
        10 => Ok(UnaryMathOp::Acosh),
        11 => Ok(UnaryMathOp::Atanh),
        12 => Ok(UnaryMathOp::Limexp),
        13 => Ok(UnaryMathOp::LimitedExp),
        14 => Ok(UnaryMathOp::Asin),
        15 => Ok(UnaryMathOp::Acos),
        16 => Ok(UnaryMathOp::Atan),
        17 => Ok(UnaryMathOp::Floor),
        18 => Ok(UnaryMathOp::Ceil),
        19 => Ok(UnaryMathOp::ExpM1),
        20 => Ok(UnaryMathOp::Ln1p),
        _ => Err(HelperError::InvalidOpcode),
    }
}

#[cfg(target_arch = "wasm32")]
struct ActiveRuntimeSession {
    frame_offset: u32,
    token: u32,
    generation: u32,
    session: WasmJitRuntimeSession,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static IDLE_RUNTIME_SESSION: Cell<Option<WasmJitRuntimeSession>> = const { Cell::new(None) };
    static ACTIVE_RUNTIME_SESSION: RefCell<Option<ActiveRuntimeSession>> = const { RefCell::new(None) };
    static NEXT_RUNTIME_GENERATION: Cell<u32> = const { Cell::new(0) };
}

/// Both zero generation and zero token mean an unbound frame. Rotation
/// followed by XOR maps exactly one nonzero generation to that token.
#[cfg(any(test, target_arch = "wasm32"))]
fn next_session_identity(previous: u32) -> (u32, u32) {
    let mut generation = previous.wrapping_add(1).max(1);
    if generation == super::abi::WASM_JIT_FRAME_MAGIC.rotate_right(13) {
        generation = generation.wrapping_add(1).max(1);
    }
    (
        generation,
        generation.rotate_left(13) ^ super::abi::WASM_JIT_FRAME_MAGIC,
    )
}

/// Invoke one secondary-module dispatch with exclusive ownership of its
/// stateful runtime context installed in the primary module.
///
/// The returned tuple always gives ownership of the session back to the
/// caller, including validation failures. `invoke` must synchronously call a
/// generated module; no session capability survives this function.
#[cfg(target_arch = "wasm32")]
pub fn with_runtime_session<R>(
    frame_offset: u32,
    session: WasmJitRuntimeSession,
    invoke: impl FnOnce() -> R,
) -> (Result<R, String>, WasmJitRuntimeSession) {
    if ACTIVE_RUNTIME_SESSION.with(|active| active.borrow().is_some()) {
        return (
            Err("WASM JIT runtime session dispatch cannot be nested".to_owned()),
            session,
        );
    }
    let Some(frame) = (unsafe { validated_frame(frame_offset) }) else {
        return (
            Err("WASM JIT runtime session received an invalid evaluation frame".to_owned()),
            session,
        );
    };
    let (generation, token) = NEXT_RUNTIME_GENERATION.with(|next| {
        let identity = next_session_identity(next.get());
        next.set(identity.0);
        identity
    });
    frame.session_token = token;
    frame.session_generation = generation;
    ACTIVE_RUNTIME_SESSION.with(|active| {
        *active.borrow_mut() = Some(ActiveRuntimeSession {
            frame_offset,
            token,
            generation,
            session,
        });
    });

    let result = invoke();
    let active = ACTIVE_RUNTIME_SESSION
        .with(|active| active.borrow_mut().take())
        .expect("active WASM JIT runtime session is owned until synchronous dispatch returns");
    if let Some(frame) = unsafe { validated_frame(frame_offset) }
        && frame.session_token == token
        && frame.session_generation == generation
    {
        frame.session_token = 0;
        frame.session_generation = 0;
    }
    (Ok(result), active.session)
}

/// Helpers that load the variable array or validate a slot against its length.
/// Keep the worker and the independent Wasmi harness on the same contract.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn helper_reads_variables(opcode: i32) -> bool {
    matches!(opcode, 1 | 2 | 463)
}

/// Host capability imported by generated secondary modules.
///
/// The JavaScript worker forwards the call to this primary-module export. A
/// generated module has no access to arbitrary JavaScript or DOM capabilities.
#[cfg(target_arch = "wasm32")]
#[allow(clippy::too_many_arguments)]
pub fn eval_op_v1(
    frame_offset: u32,
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operand0: f64,
    operand1: f64,
    operand2: f64,
    operand3: f64,
    operand4: f64,
) -> f64 {
    let Some((frame, variables)) = (unsafe { validated_frame_and_variables(frame_offset) }) else {
        // The generated caller checks status in the frame. On a malformed
        // frame there may be nowhere to write one. Trap across the Wasm
        // import boundary before any helper or session can run.
        core::arch::wasm32::unreachable();
    };
    let variables = if helper_reads_variables(opcode) {
        variables
    } else {
        &[]
    };
    let operands = [operand0, operand1, operand2, operand3, operand4];
    let token = frame.session_token;
    let generation = frame.session_generation;
    let result = if uses_runtime_session(opcode, aux0, token, generation) {
        ACTIVE_RUNTIME_SESSION.with(|active| {
            let mut active = active.borrow_mut();
            let active = active
                .as_mut()
                .ok_or(HelperError::StatefulRuntimeUnavailable)?;
            if token == 0
                || generation == 0
                || active.frame_offset != frame_offset
                || active.token != token
                || active.generation != generation
            {
                return Err(HelperError::StatefulRuntimeUnavailable);
            }
            evaluate_helper_with_session(
                opcode,
                aux0,
                aux1,
                aux2,
                operands,
                variables,
                Some(&mut active.session),
            )
        })
    } else {
        evaluate_helper(opcode, aux0, aux1, aux2, operands, variables)
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            frame.error_status = WASM_JIT_STATUS_RUNTIME_ERROR;
            if let HelperError::InvalidIntegerOperation(error) = error {
                record_refusal(frame_offset, crate::vm::VmError::integer_operation(error));
            }
            0.0
        }
    }
}

/// Keep the first `refusal` of the run on the frame at `frame_offset`. A frame
/// with no session, as an analysis's own kernels use, keeps its status alone.
#[cfg(target_arch = "wasm32")]
fn record_refusal(frame_offset: u32, refusal: crate::vm::VmError) {
    ACTIVE_RUNTIME_SESSION.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut()
            && active.frame_offset == frame_offset
        {
            active.session.refusal.get_or_insert(refusal);
        }
    });
}

/// Variable-arity host capability for bounded arithmetic and stateful operations.
///
/// Operands reside in the authenticated trailing region of `frame_offset`;
/// callers supply only the count, never a linear-memory pointer. ABI v6+
/// allowlists Zi value and derivative operations; ABI v13 adds pure quotient sums.
#[cfg(target_arch = "wasm32")]
pub fn eval_op_slice_v1(
    frame_offset: u32,
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operand_count: i32,
) -> f64 {
    let operand_count = match u32::try_from(operand_count)
        .ok()
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| *count <= WASM_JIT_MAX_SLICE_OPERANDS)
    {
        Some(count) => count,
        None => {
            unsafe { record_frame_status(frame_offset, WASM_JIT_STATUS_ABI_MISMATCH) };
            return 0.0;
        }
    };
    let Some((frame, operands)) =
        (unsafe { validated_frame_and_slice_operands(frame_offset, operand_count) })
    else {
        unsafe { record_frame_status(frame_offset, WASM_JIT_STATUS_ABI_MISMATCH) };
        return 0.0;
    };
    if let Some(call) = spice_call(opcode, operand_count) {
        return crate::jit::spice::evaluate(call, operands).unwrap_or_else(|_| {
            frame.error_status = super::abi::WASM_JIT_STATUS_SPICE_WIDE;
            0.0
        });
    }
    let token = frame.session_token;
    let generation = frame.session_generation;
    let result = if opcode == 251 {
        evaluate_sum_products_div(aux0, aux1, aux2, operands)
    } else {
        ACTIVE_RUNTIME_SESSION.with(|active| {
            let mut active = active.borrow_mut();
            let active = active
                .as_mut()
                .ok_or(HelperError::StatefulRuntimeUnavailable)?;
            if token == 0
                || generation == 0
                || active.frame_offset != frame_offset
                || active.token != token
                || active.generation != generation
            {
                return Err(HelperError::StatefulRuntimeUnavailable);
            }
            evaluate_slice_helper_with_session(
                opcode,
                aux0,
                aux1,
                aux2,
                operands,
                &mut active.session,
            )
        })
    };
    match result {
        Ok(value) => value,
        Err(_) => {
            frame.error_status = WASM_JIT_STATUS_RUNTIME_ERROR;
            0.0
        }
    }
}

/// The SPICE expression function `opcode` names on an import handed `count`
/// operands, or `None` for any other opcode.
pub(crate) fn spice_call(opcode: i32, count: usize) -> Option<crate::jit::spice::SpiceCall> {
    let code = u32::try_from(opcode.checked_sub(super::codegen::SPICE_OPCODE_BASE)?).ok()?;
    crate::jit::spice::SpiceCall::new(crate::jit::spice::SpiceFunction::from_code(code)?, count)
}

/// The table operation `opcode` names, when it reads `arity` operands: the
/// SPICE calls the emitter passes in registers, found with one lookup, so a
/// compiled expression's `exp` or `tanh` pays no general call decoding.
#[inline(always)]
fn spice_op(opcode: i32, arity: usize) -> Option<rspice_veriloga_runtime::spice_expr::SpiceOp> {
    let index = usize::try_from(opcode.checked_sub(super::codegen::SPICE_OPCODE_BASE)?).ok()?;
    let op = *rspice_veriloga_runtime::spice_expr::SpiceOp::ALL.get(index)?;
    if op.arity() == arity { Some(op) } else { None }
}

/// Frame-free unary transcendental capability imported by generated modules.
///
/// Deliberately not `wasm32`-gated and deliberately not taking a frame: this
/// is the hot path, it reads no simulator state, and it is host-testable
/// against the same `constant_unary_math` the bytecode and native backends
/// call. An opcode outside the emitted range cannot be produced by the
/// emitter; returning NaN for one keeps the failure loud, because every
/// consumer of a value entry rejects a non-finite result with a typed error.
///
/// Always inlined into the worker's export, so a kernel's call reaches the
/// operation in one step even in the size-optimised browser build.
#[inline(always)]
pub fn math1_v1(opcode: i32, value: f64) -> f64 {
    if let Some(op) = spice_op(opcode, 1) {
        return op.eval(&[value]);
    }
    if let Some(call) = spice_call(opcode, 1) {
        return crate::jit::spice::evaluate(call, &[value]).unwrap_or(f64::NAN);
    }
    match unary(opcode - 100) {
        Ok(op) => constant_unary_math(op, value),
        Err(_) => f64::NAN,
    }
}

/// Frame-free binary transcendental capability. See [`math1_v1`].
#[inline(always)]
pub fn math2_v1(opcode: i32, left: f64, right: f64) -> f64 {
    if let Some(op) = spice_op(opcode, 2) {
        return op.eval(&[left, right]);
    }
    if let Some(call) = spice_call(opcode, 2) {
        return crate::jit::spice::evaluate(call, &[left, right]).unwrap_or(f64::NAN);
    }
    match binary(opcode - 200) {
        Ok(op) => constant_binary_math(op, left, right),
        Err(_) => f64::NAN,
    }
}

/// Opcodes the scalar capability answers out of the active runtime session.
///
/// `eval_op_v1` lends the session to exactly these, so an emitted opcode
/// missing from the set is refused in the browser worker while the
/// interpreter and the machine backends — which never consult this predicate
/// — evaluate the same model. 480 and 482 were missing: an `idt` carrying an
/// initial condition and every `ddt` tangent respectively.
///
/// The slice-only operations are included so a mistaken scalar call
/// reaches the diagnostic that requires the slice helper.
#[cfg(any(test, target_arch = "wasm32"))]
fn is_stateful_opcode(opcode: i32) -> bool {
    matches!(
        opcode,
        400..=429 | 432 | 440..=449 | 460..=466 | 470..=471 | 480..=485
    )
}

/// Comparisons and primal readbacks are pure outside a model evaluation.
/// Inside one, route them through the same tape as the integration sites
/// so a replay seed cannot change a bias-time choice. Checked tangents
/// (340, 1) always return their current value.
#[cfg(any(test, target_arch = "wasm32"))]
fn uses_runtime_session(opcode: i32, aux0: i32, token: u32, generation: u32) -> bool {
    is_stateful_opcode(opcode)
        || ((opcode == 253 || (opcode == 340 && aux0 == 0)) && (token != 0 || generation != 0))
}

/// Wasm32 addresses fit in u32, but the exclusive end of the last page
/// is 2^32. Widen the page count and every endpoint before arithmetic.
#[cfg(any(test, target_arch = "wasm32"))]
fn memory_byte_len(pages: usize) -> u64 {
    (pages as u64) * 65_536
}

#[cfg(any(test, target_arch = "wasm32"))]
fn checked_region_end(offset: u32, len: u64, memory_bytes: u64) -> Option<u64> {
    let end = u64::from(offset).checked_add(len)?;
    (end <= memory_bytes).then_some(end)
}

#[cfg(target_arch = "wasm32")]
unsafe fn validated_frame(frame_offset: u32) -> Option<&'static mut WasmJitEvalFrame> {
    let memory_bytes = memory_byte_len(core::arch::wasm32::memory_size(0));
    let frame = unsafe { validated_frame_header(frame_offset, memory_bytes) }?;
    if frame.byte_len < WASM_JIT_EVAL_FRAME_BYTES || frame.byte_len > WASM_JIT_MAX_EVAL_FRAME_BYTES
    {
        return None;
    }
    checked_region_end(frame_offset, frame.byte_len.into(), memory_bytes)?;
    Some(frame)
}

#[cfg(target_arch = "wasm32")]
unsafe fn validated_frame_header(
    frame_offset: u32,
    memory_bytes: u64,
) -> Option<&'static mut WasmJitEvalFrame> {
    checked_region_end(frame_offset, WASM_JIT_EVAL_FRAME_BYTES.into(), memory_bytes)?;
    let frame_start = frame_offset as usize;
    if frame_start == 0 || !frame_start.is_multiple_of(align_of::<WasmJitEvalFrame>()) {
        return None;
    }
    let frame = unsafe { &mut *(frame_start as *mut WasmJitEvalFrame) };
    if frame.magic != WASM_JIT_FRAME_MAGIC || frame.abi_version != WASM_JIT_ABI_VERSION {
        return None;
    }
    Some(frame)
}

#[cfg(target_arch = "wasm32")]
unsafe fn record_frame_status(frame_offset: u32, status: i32) {
    let Some(frame) = (unsafe { validated_frame(frame_offset) }) else {
        // A bad operand count on a valid frame has a status. A malformed
        // frame cannot safely carry one, just as in the scalar helper.
        core::arch::wasm32::unreachable();
    };
    frame.error_status = status;
}

#[cfg(target_arch = "wasm32")]
unsafe fn validated_frame_and_slice_operands(
    frame_offset: u32,
    operand_count: usize,
) -> Option<(&'static mut WasmJitEvalFrame, &'static [f64])> {
    if operand_count > WASM_JIT_MAX_SLICE_OPERANDS {
        return None;
    }
    let frame = unsafe { validated_frame(frame_offset) }?;
    let operand_bytes = operand_count.checked_mul(size_of::<f64>())?;
    let required_len = usize::try_from(WASM_JIT_SLICE_OPERANDS_OFFSET)
        .ok()?
        .checked_add(operand_bytes)?;
    if usize::try_from(frame.byte_len).ok()? < required_len {
        return None;
    }
    let operands = if operand_count == 0 {
        &[]
    } else {
        let operands_start =
            usize::try_from(u64::from(frame_offset) + u64::from(WASM_JIT_SLICE_OPERANDS_OFFSET))
                .ok()?;
        unsafe { std::slice::from_raw_parts(operands_start as *const f64, operand_count) }
    };
    Some((frame, operands))
}

/// Last frame that passed full validation, and the memory size it was checked
/// against.
///
/// Every helper call used to re-derive the frame and variable slices from raw
/// offsets: a `memory.size` probe, a magic and ABI check, and an overlap test,
/// per `exp()`. One evaluation drives thousands of those against the same
/// frame. Caching the validated result collapses that to once per frame, and
/// the guard is exact rather than heuristic — a changed offset, a grown
/// memory, or a rewritten frame header all miss and revalidate.
#[cfg(target_arch = "wasm32")]
struct ValidatedFrameCache {
    frame_offset: u32,
    memory_bytes: u64,
    byte_len: u32,
    variables_ptr: u32,
    variables_len: u32,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static VALIDATED_FRAME: Cell<Option<ValidatedFrameCache>> = const { Cell::new(None) };
}

#[cfg(target_arch = "wasm32")]
unsafe fn validated_frame_and_variables(
    frame_offset: u32,
) -> Option<(&'static mut WasmJitEvalFrame, &'static [f64])> {
    let memory_bytes = memory_byte_len(core::arch::wasm32::memory_size(0));
    let cached = VALIDATED_FRAME.with(|slot| {
        let cached = slot.take();
        let hit = cached.as_ref().is_some_and(|entry| {
            entry.frame_offset == frame_offset && entry.memory_bytes == memory_bytes
        });
        slot.set(cached);
        hit
    });
    if cached {
        // Safety: the offsets in the cache passed the full validation below
        // against this exact memory size, and linear memory never shrinks.
        // The header is re-read because only the offsets were authenticated.
        let frame = unsafe { &mut *(frame_offset as usize as *mut WasmJitEvalFrame) };
        if frame.magic == WASM_JIT_FRAME_MAGIC
            && frame.abi_version == WASM_JIT_ABI_VERSION
            && frame.byte_len >= WASM_JIT_EVAL_FRAME_BYTES
        {
            let variables_ptr = frame.variables_ptr;
            let variables_len = frame.variables_len;
            let unchanged = VALIDATED_FRAME.with(|slot| {
                let entry = slot.take();
                let unchanged = entry.as_ref().is_some_and(|entry| {
                    entry.byte_len == frame.byte_len
                        && entry.variables_ptr == variables_ptr
                        && entry.variables_len == variables_len
                });
                slot.set(entry);
                unchanged
            });
            if unchanged {
                let variables = if variables_len == 0 {
                    &[][..]
                } else {
                    unsafe {
                        std::slice::from_raw_parts(
                            variables_ptr as usize as *const f64,
                            variables_len as usize,
                        )
                    }
                };
                return Some((frame, variables));
            }
        }
        VALIDATED_FRAME.with(|slot| slot.set(None));
    }
    let validated = unsafe { validate_frame_and_variables_uncached(frame_offset, memory_bytes) }?;
    VALIDATED_FRAME.with(|slot| {
        slot.set(Some(ValidatedFrameCache {
            frame_offset,
            memory_bytes,
            byte_len: validated.0.byte_len,
            variables_ptr: validated.0.variables_ptr,
            variables_len: validated.0.variables_len,
        }));
    });
    Some(validated)
}

#[cfg(target_arch = "wasm32")]
unsafe fn validate_frame_and_variables_uncached(
    frame_offset: u32,
    memory_bytes: u64,
) -> Option<(&'static mut WasmJitEvalFrame, &'static [f64])> {
    let frame_start = u64::from(frame_offset);
    let frame = unsafe { validated_frame(frame_offset) }?;
    let frame_end = frame_start + u64::from(frame.byte_len);
    let variables_start = u64::from(frame.variables_ptr);
    let variables_len = frame.variables_len as usize;
    let variable_bytes = u64::from(frame.variables_len) * size_of::<f64>() as u64;
    let variables_end = checked_region_end(frame.variables_ptr, variable_bytes, memory_bytes)?;
    if !variables_start.is_multiple_of(align_of::<f64>() as u64)
        || (variables_len != 0 && variables_start == 0)
        || variable_bytes > isize::MAX as u64
        || (variables_len != 0 && frame_start < variables_end && variables_start < frame_end)
    {
        return None;
    }
    let variables = if variables_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(frame.variables_ptr as *const f64, variables_len) }
    };
    Some((frame, variables))
}

#[cfg(target_arch = "wasm32")]
use std::mem::{align_of, size_of};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_generation_skips_both_unbound_session_sentinels() {
        let reserved = super::super::abi::WASM_JIT_FRAME_MAGIC.rotate_right(13);
        for (start, expected) in [
            (reserved - 2, reserved - 1),
            (reserved - 1, reserved + 1),
            (reserved, reserved + 1),
            (reserved + 1, reserved + 2),
            (u32::MAX, 1),
            (0, 1),
        ] {
            let (generation, token) = next_session_identity(start);
            assert_eq!(generation, expected);
            assert_ne!(token, 0);
            let (next, next_token) = next_session_identity(generation);
            assert_ne!(next, generation);
            assert_ne!(next_token, token);
        }
    }

    #[test]
    fn wasm32_memory_endpoints_include_the_last_page_without_wrapping() {
        let full = memory_byte_len(65_536);
        let almost = memory_byte_len(65_535);
        assert_eq!(full, 1_u64 << 32);
        assert_eq!(almost, full - 65_536);
        for size in [almost, full] {
            let last = (size - 1) as u32;
            assert_eq!(checked_region_end(last, 1, size), Some(size));
            assert_eq!(checked_region_end(last - 7, 8, size), Some(size));
            assert_eq!(checked_region_end(last, 2, size), None);
            assert_eq!(checked_region_end(last, u64::MAX, size), None);
        }
        assert_eq!(checked_region_end(u32::MAX, 1, almost), None);
    }

    /// The register helpers find each table operation by its code alone and
    /// answer what the general decoding answers, bit for bit.
    #[test]
    fn register_helpers_find_each_table_operation_by_its_code() {
        use crate::jit::spice::{SpiceCall, evaluate};
        use rspice_veriloga_runtime::spice_expr::SpiceOp;
        let base = super::super::codegen::SPICE_OPCODE_BASE;
        let mut seen = 0;
        for &op in SpiceOp::ALL {
            let opcode = base + op as i32;
            assert_eq!(spice_op(opcode, op.arity()), Some(op), "{op:?}");
            let wrong = if op.arity() == 1 { 2 } else { 1 };
            assert_eq!(spice_op(opcode, wrong), None, "{op:?}");
            for x in [-3.5, -1.0, -0.25, 0.0, 0.5, 1.0, 2.75, 40.0] {
                let general = |operands: &[f64]| evaluate(SpiceCall::op(op), operands).unwrap();
                let (direct, expected) = match op.arity() {
                    1 => (math1_v1(opcode, x), general(&[x])),
                    2 => (math2_v1(opcode, x, 0.75 - x), general(&[x, 0.75 - x])),
                    _ => continue,
                };
                assert_eq!(direct.to_bits(), expected.to_bits(), "{op:?} at {x}");
                seen += 1;
            }
        }
        assert!(seen > 0);
        assert_eq!(spice_op(base - 1, 1), None);
        assert_eq!(spice_op(base + SpiceOp::ALL.len() as i32, 1), None);
    }

    /// Every opcode `helper_descriptor` can address through the scalar
    /// capability, so the predicate deciding whether `eval_op_v1` lends the
    /// session covers the whole emitted set. An omitted opcode takes the
    /// session-free path, refuses, and fails only in the browser worker: the
    /// interpreter and the machine backends never consult this predicate, so
    /// the same model runs everywhere else. 480 and 482 shipped that way.
    ///
    /// Variable-arity operations arrive at `eval_op_slice_v1`, which
    /// lends the session unconditionally. They are classified here as well so
    /// that the scalar entry point's own refusal -- "the slice helper is
    /// required" -- stays reachable with its diagnostic rather than as a bare
    /// frame status.
    #[test]
    fn emitted_stateful_helpers_require_the_active_runtime_session() {
        for opcode in [
            400, 402, 403, 404, 405, 410, 411, 412, 420, 421, 422, 423, 424, 425, 426, 427, 428,
            429, 432, 440, 442, 443, 444, 445, 446, 447, 448, 449, 460, 461, 462, 463, 464, 465,
            466, 470, 471, 480, 481, 482, 483, 484, 485,
        ] {
            assert!(
                is_stateful_opcode(opcode),
                "opcode {opcode} must dispatch through the session"
            );
            assert_eq!(
                evaluate_helper(opcode, 0, 0, 0, [0.0; 5], &[]),
                Err(HelperError::StatefulRuntimeUnavailable)
            );
        }
    }
    use crate::vm::IntegrationCoefficients;

    #[test]
    fn analog_occurrence_rejects_invalid_or_missing_slots() {
        for (slot, len) in [(0.0, 0), (1.0, 1), (-1.0, 1), (0.5, 1), (f64::NAN, 1)] {
            let mut context = VmContext::new(0);
            context.variables.resize(len, 0.0);
            context.begin_stateful_evaluation();
            let mut session = WasmJitRuntimeSession::new(context);
            let result = evaluate_helper_with_session(
                463,
                0,
                0,
                0,
                [1.0, slot, 0.0, 0.0, 0.0],
                &[0.0; 1][..len],
                Some(&mut session),
            );
            assert_eq!(result, Err(HelperError::StatefulRuntimeFailed));
            assert!(session.take_error().unwrap().contains("slot is invalid"));
        }
    }

    #[test]
    fn analog_occurrences_keep_order_and_ignore_observations() {
        use crate::analog_occurrences::{AnalogAssignmentOccurrence, AnalogOccurrenceJournal};

        let mut context = VmContext::with_states(0, 0);
        context.variables.resize(3, 0.0);
        context.analog_occurrences = Some(Box::new(AnalogOccurrenceJournal::new(&[1, 2])));
        context.begin_stateful_evaluation();
        let mut session = WasmJitRuntimeSession::new(context);
        assert!(is_stateful_opcode(463));
        assert_eq!(
            evaluate_helper(463, 0, 0, 0, [0.0; 5], &[0.0; 3]),
            Err(HelperError::StatefulRuntimeUnavailable)
        );
        for (member, slot) in [2.0, 1.0].into_iter().enumerate() {
            assert_eq!(
                evaluate_helper_with_session(
                    463,
                    0,
                    0,
                    0,
                    [1.0, slot, 8.0, member as f64, 0.0],
                    &[0.0; 3],
                    Some(&mut session)
                ),
                Ok(1.0)
            );
        }
        session.context_mut().begin_stateful_observation();
        assert_eq!(
            evaluate_helper_with_session(
                463,
                0,
                0,
                0,
                [2.0, 2.0, 0.0, 0.0, 0.0],
                &[0.0; 3],
                Some(&mut session)
            ),
            Ok(2.0)
        );
        assert_eq!(
            session
                .context()
                .analog_occurrences
                .as_ref()
                .unwrap()
                .records()
                .unwrap(),
            &[
                AnalogAssignmentOccurrence {
                    group: 0,
                    variable: 2,
                    counter: 1
                },
                AnalogAssignmentOccurrence {
                    group: 0,
                    variable: 1,
                    counter: 1
                },
            ]
        );
        session.context_mut().record_task_effects = true;
        assert_eq!(
            evaluate_helper_with_session(
                463,
                0,
                0,
                0,
                [3.0, 2.0, 0.0, 0.0, 0.0],
                &[0.0; 3],
                Some(&mut session)
            ),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(
            session
                .context()
                .analog_occurrences
                .as_ref()
                .unwrap()
                .records()
                .is_err()
        );

        let compiler = crate::VerilogACompiler::new(crate::CompilerOptions {
            enable_ams: true,
            ..crate::CompilerOptions::default()
        });
        let report = compiler
            .compile_runtime_with_qualifications(
                "module ordered(p); inout p; electrical p; real a[0:1]; integer seen; \
                 initial seen=0; always @(a) seen=seen+1; analog begin \
                 @(timer(1n)) begin a[1]=0.5; a[0]=0.25; end V(p)<+seen; end endmodule",
                None,
                crate::RuntimeQualificationOptions::NONE,
            )
            .unwrap();
        super::super::compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
    }

    #[test]
    fn pure_helper_matches_shared_constant_semantics() {
        let variables = [3.0, 5.0, 7.0];
        assert_eq!(
            evaluate_helper(1, 0, 3, 0, [1.2, 0.0, 0.0, 0.0, 0.0], &variables),
            Ok(5.0)
        );
        assert_eq!(
            evaluate_helper(2, 0, 3, 0, [1.2, 0.0, 0.0, 0.0, 0.0], &variables),
            Ok(1.0)
        );
        assert_eq!(
            evaluate_helper(100, 0, 0, 0, [2.0, 0.0, 0.0, 0.0, 0.0], &variables),
            Ok(2.0_f64.exp())
        );
        assert_eq!(
            evaluate_helper(200, 0, 0, 0, [2.0, 3.0, 0.0, 0.0, 0.0], &variables),
            Ok(8.0)
        );
        assert_eq!(
            evaluate_helper(303, 0, 0, 0, [6.0, 3.0, 0.0, 0.0, 0.0], &variables),
            Ok(2.0)
        );
        assert_eq!(evaluate_helper(430, 0, 0, 0, [9.0; 5], &variables), Ok(0.0));
        assert_eq!(evaluate_helper(431, 0, 0, 0, [9.0; 5], &variables), Ok(0.0));
    }

    #[test]
    fn helper_fails_closed_for_bounds_invalid_integers_and_uninstalled_state() {
        let variables = [1.0];
        for raw_index in [2.0, f64::NAN, f64::INFINITY, 1.0e300] {
            assert_eq!(
                evaluate_helper(1, 0, 1, 0, [raw_index, 0.0, 0.0, 0.0, 0.0], &variables,),
                Err(HelperError::InvalidDynamicIndex)
            );
        }
        assert_eq!(
            evaluate_helper(301, 0, 0, 0, [1.0, 64.0, 0.0, 0.0, 0.0], &variables),
            Ok(0.0)
        );
        assert!(matches!(
            evaluate_helper(301, 0, 0, 0, [1.0, f64::NAN, 0.0, 0.0, 0.0], &variables),
            Err(HelperError::InvalidIntegerOperation(
                IntegerRuntimeError::NonFiniteOperand { .. }
            ))
        ));
        assert_eq!(
            evaluate_helper(
                300,
                0,
                0,
                0,
                [f64::INFINITY, 0.0, 0.0, 0.0, 0.0],
                &variables
            ),
            Err(HelperError::InvalidIntegerOperation(
                IntegerRuntimeError::NonFiniteOperand {
                    value: f64::INFINITY
                }
            ))
        );
        assert_eq!(
            evaluate_helper(440, 0, 0, 0, [0.0; 5], &variables),
            Err(HelperError::StatefulRuntimeUnavailable)
        );
    }

    #[test]
    fn session_rejects_invalid_integration_configuration_before_dispatch() {
        let mut context = VmContext::with_states(0, 1);
        context.try_set_timestep(0.5).unwrap();
        context.state_values_prev[0] = 2.0;
        context.state_values_older[0] = 1.5;
        context.state_derivatives_prev[0] = 0.25;
        context.state_initialized[0] = true;
        let mut session = WasmJitRuntimeSession::new(context);

        let accepted_before = session.context().accepted_checkpoint().unwrap();
        let candidate_before = session.context().state_values.clone();
        let derivatives_before = session.context().state_derivatives.clone();
        let timestep_before = session.context().timestep();
        let integration_before = session.context().integration_coefficients();

        let invalid = IntegrationCoefficients {
            active: true,
            derivative_scale: 1.0,
            previous_value_scale: f64::MAX,
            older_value_scale: -f64::MAX,
            previous_derivative_scale: 0.0,
        };
        assert!(
            session
                .context_mut()
                .try_set_integration_coefficients(invalid)
                .is_err()
        );
        assert!(session.context_mut().try_set_timestep(-1.0).is_err());

        assert_eq!(
            session.context().accepted_checkpoint().unwrap(),
            accepted_before
        );
        assert_eq!(session.context().state_values, candidate_before);
        assert_eq!(session.context().state_derivatives, derivatives_before);
        assert_eq!(
            session.context().timestep().to_bits(),
            timestep_before.to_bits()
        );
        assert_eq!(
            session.context().integration_coefficients(),
            integration_before
        );
        assert_eq!(session.take_error(), None);

        let derivative = evaluate_helper_with_session(
            440,
            0,
            0,
            0,
            [3.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("valid stateful helper remains dispatchable after rejected updates");
        assert_eq!(derivative, 2.0);
    }

    #[test]
    fn integration_helpers_preserve_history_during_small_signal_queries() {
        for analysis in [1, 3] {
            let mut context = VmContext::with_states(0, 1);
            context.analysis_type = analysis;
            let accepted = context.accepted_checkpoint().unwrap();
            let mut session = WasmJitRuntimeSession::new(context);
            for (opcode, operands, expected) in [
                (440, [2.0, 0.0, 0.0, 0.0, 0.0], 0.0),
                (442, [2.0, 3.0, 0.0, 0.0, 0.0], 3.0),
                (444, [2.0, 3.0, 2.0, 0.0, 0.0], 1.0),
            ] {
                let value = evaluate_helper_with_session(
                    opcode,
                    0,
                    0,
                    0,
                    operands,
                    &[],
                    Some(&mut session),
                )
                .unwrap();
                assert_eq!(value, expected);
                assert_eq!(session.context().accepted_checkpoint().unwrap(), accepted);
                assert_eq!(session.context().state_values, vec![0.0]);
                assert_eq!(session.context().state_derivatives, vec![0.0]);
                let mut invalid = operands;
                invalid[0] = f64::NAN;
                assert!(
                    evaluate_helper_with_session(opcode, 0, 0, 0, invalid, &[], Some(&mut session))
                        .is_err()
                );
                assert!(session.take_error().is_some());
                assert_eq!(session.context().accepted_checkpoint().unwrap(), accepted);
            }
        }
    }

    #[test]
    fn stateful_helpers_share_reference_vm_candidate_semantics() {
        let mut context = VmContext::with_states(0, 1);
        context.state_values_prev[0] = 2.0;
        context.state_values_older[0] = 1.5;
        context.state_initialized[0] = true;
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(0.1).expect("a representable interval"),
            )
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);

        let derivative = evaluate_helper_with_session(
            440,
            0,
            0,
            0,
            [3.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate ddt state through reference VM semantics");
        assert_eq!(derivative, 10.0);
        assert_eq!(session.context().state_values[0], 3.0);
        assert_eq!(session.context().state_derivatives[0], 10.0);
        assert!(session.context().state_initialized[0]);
        assert_eq!(session.context().state_candidate_valid[0], 1);
        session.context_mut().time = 1.0;
        assert!(session.take_error().is_none());
        assert_eq!(session.into_context().time, 1.0);
    }

    #[test]
    fn event_helper_accepts_runtime_direction_and_default_optional_operands() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_cross_detectors(1);
        let mut session = WasmJitRuntimeSession::new(context);

        assert_eq!(
            evaluate_helper_with_session(
                426,
                0,
                0,
                0,
                [-1.0, -1.0, 0.0, 0.0, 1.0],
                &[],
                Some(&mut session),
            ),
            Ok(0.0)
        );
        session
            .context_mut()
            .advance_state()
            .expect("accept initial event state");

        session.context_mut().time = 1.0;
        assert_eq!(
            evaluate_helper_with_session(
                426,
                0,
                0,
                0,
                [1.0, 1.0, 0.0, 0.0, 1.0],
                &[],
                Some(&mut session),
            ),
            Ok(1.0)
        );
        session
            .context_mut()
            .advance_state()
            .expect("accept rising event state");

        session.context_mut().time = 2.0;
        assert_eq!(
            evaluate_helper_with_session(
                426,
                0,
                0,
                0,
                [-1.0, -1.0, 0.0, 0.0, 1.0],
                &[],
                Some(&mut session),
            ),
            Ok(1.0),
            "browser helper must consume the runtime -1 direction on the falling edge"
        );
    }

    #[test]
    fn last_crossing_helper_preserves_fractional_times_and_runtime_direction() {
        for (direction, rising, falling) in [(1.0, 0.5, 0.5), (-1.0, -1.0, 2.75), (0.0, 0.5, 2.75)]
        {
            let mut context = VmContext::default();
            context.analysis_type = 2;
            context.allocate_cross_detectors(1);
            let mut session = WasmJitRuntimeSession::new(context);
            for (time, voltage, expected) in
                [(0.0, -1.0, -1.0), (2.0, 3.0, rising), (3.0, -1.0, falling)]
            {
                session.context_mut().time = time;
                for _ in 0..2 {
                    assert_eq!(
                        evaluate_helper_with_session(
                            428,
                            0,
                            0,
                            0,
                            [voltage, direction, 0.0, 0.0, 0.0],
                            &[],
                            Some(&mut session)
                        ),
                        Ok(expected),
                    );
                }
                session.context_mut().advance_state().unwrap();
            }
            assert!(
                evaluate_helper_with_session(
                    428,
                    0,
                    0,
                    0,
                    [1.0, 2.0, 0.0, 0.0, 0.0],
                    &[],
                    Some(&mut session)
                )
                .is_err()
            );
            assert!(session.take_error().is_some());
        }
    }

    #[test]
    fn timer_helper_replays_only_valid_incoming_sites() {
        let mut context = VmContext::default();
        context.timer_firings.configure(2);
        context.analysis_type = 2;
        context.time = 1.125;
        context.try_set_timestep(1.125).unwrap();
        context.begin_stateful_evaluation_with_tasks(true);
        let mut session = WasmJitRuntimeSession::new(context);
        let sample = |session: &mut WasmJitRuntimeSession, site, start, enable| {
            evaluate_helper_with_session(
                422,
                site,
                0,
                0,
                [start, 0.0, 0.0, enable, 0.0],
                &[],
                Some(session),
            )
        };
        assert_eq!(sample(&mut session, 0, 1.125, 1.0), Ok(0.0));
        assert_eq!(sample(&mut session, 1, 1.0, 0.0), Ok(0.0));
        session.context_mut().start_event_pass();
        session
            .context_mut()
            .begin_stateful_evaluation_with_tasks(true);
        assert_eq!(sample(&mut session, 0, 1.125, 0.0), Ok(1.0));
        assert_eq!(sample(&mut session, 1, 1.0, 1.0), Ok(0.0));
        assert!(sample(&mut session, 2, 1.0, 1.0).is_err());
        assert!(session.take_error().unwrap().contains("timer slot"));
    }

    #[test]
    fn timer_helper_is_inactive_outside_transient() {
        for analysis_type in [0, 1, 3, 4] {
            let mut context = VmContext::default();
            context.analysis_type = analysis_type;
            let mut session = WasmJitRuntimeSession::new(context);
            assert_eq!(
                evaluate_helper_with_session(
                    422,
                    0,
                    0,
                    0,
                    [0.0, 0.0, 0.0, 1.0, 0.0],
                    &[],
                    Some(&mut session),
                ),
                Ok(0.0),
                "analysis {analysis_type}"
            );
            assert_eq!(session.context().timer_event_step_bound(), None);
            assert!(session.take_error().is_none());
        }

        let mut transient = VmContext::default();
        transient.analysis_type = 2;
        let mut session = WasmJitRuntimeSession::new(transient);
        assert_eq!(
            evaluate_helper_with_session(
                422,
                0,
                0,
                0,
                [0.0, 0.0, 0.0, 1.0, 0.0],
                &[],
                Some(&mut session),
            ),
            Ok(1.0)
        );
    }

    #[test]
    fn laplace_derivative_helper_matches_vm_and_preserves_filter_state() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.try_set_timestep(0.5).unwrap();
        context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 1.0])
                .expect("valid first-order Laplace filter"),
        );
        let accepted = context.laplace_filters[0].checkpoint();
        let mut session = WasmJitRuntimeSession::new(context);

        let derivative = evaluate_helper_with_session(
            432,
            0,
            0,
            0,
            [2.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Laplace derivative through reference VM semantics");
        assert!((derivative - (2.0 / 3.0)).abs() <= 1.0e-15);
        assert_eq!(session.context().laplace_filters[0].checkpoint(), accepted);
        assert!(session.take_error().is_none());

        let mut missing = WasmJitRuntimeSession::new(VmContext::default());
        assert_eq!(
            evaluate_helper_with_session(
                432,
                0,
                0,
                0,
                [1.0, 0.0, 0.0, 0.0, 0.0],
                &[],
                Some(&mut missing),
            ),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(missing.take_error().is_some_and(|error| {
            error.contains("Laplace derivative filter")
                && error.contains("outside preallocated length")
        }));
    }

    #[test]
    fn laplace_helpers_follow_trapezoidal_and_gear2_reference_semantics() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.laplace_filters.push(
            crate::laplace::StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 1.0])
                .expect("valid first-order Laplace filter"),
        );
        let mut session = WasmJitRuntimeSession::new(context);

        // Seed x[n-1] and x[n-2] from the transient operating point. For
        // H(s)=1/(s+1) and u=1, the equilibrium state and output are both 1.
        let operating_point = evaluate_helper_with_session(
            420,
            0,
            0,
            0,
            [1.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Laplace operating-point candidate");
        assert_eq!(operating_point.to_bits(), 1.0_f64.to_bits());
        session
            .context_mut()
            .advance_state()
            .expect("accept Laplace operating-point candidate");

        let trapezoidal = IntegrationCoefficients {
            active: true,
            derivative_scale: 4.0,
            previous_value_scale: 4.0,
            older_value_scale: 0.0,
            previous_derivative_scale: 1.0,
        };
        session
            .context_mut()
            .try_set_integration_coefficients(trapezoidal)
            .expect("install trapezoidal rule");
        session.context_mut().begin_stateful_evaluation();

        let accepted_before_trapezoidal = session.context().laplace_filters[0].checkpoint();
        let trapezoidal_gain = evaluate_helper_with_session(
            432,
            0,
            0,
            0,
            [1.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate trapezoidal Laplace derivative");
        assert!((trapezoidal_gain - 0.2).abs() <= 8.0 * f64::EPSILON);
        assert_eq!(
            session.context().laplace_filters[0].checkpoint(),
            accepted_before_trapezoidal,
            "the WASM derivative helper must remain read-only"
        );

        // (4I-A)x = 4*x_prev + xdot_prev + u = 7 for A=-1.
        let trapezoidal_output = evaluate_helper_with_session(
            420,
            0,
            0,
            0,
            [3.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate trapezoidal Laplace candidate");
        assert!((trapezoidal_output - 1.4).abs() <= 16.0 * f64::EPSILON);
        session
            .context_mut()
            .advance_state()
            .expect("accept trapezoidal Laplace candidate");

        let gear2 = IntegrationCoefficients {
            active: true,
            derivative_scale: 3.0,
            previous_value_scale: 4.0,
            older_value_scale: -1.0,
            previous_derivative_scale: 0.0,
        };
        session
            .context_mut()
            .try_set_integration_coefficients(gear2)
            .expect("install Gear-2 rule");
        session.context_mut().begin_stateful_evaluation();

        let gear2_gain = evaluate_helper_with_session(
            432,
            0,
            0,
            0,
            [1.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Gear-2 Laplace derivative");
        assert!((gear2_gain - 0.25).abs() <= 8.0 * f64::EPSILON);

        // (3I-A)x = 4*1.4 - 1.0 + 6.0 = 10.6 for A=-1.
        let gear2_output = evaluate_helper_with_session(
            420,
            0,
            0,
            0,
            [6.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Gear-2 Laplace candidate");
        assert!((gear2_output - 2.65).abs() <= 32.0 * f64::EPSILON);
        assert!(session.take_error().is_none());
    }

    #[test]
    fn framed_integral_tangent_tracks_its_column_and_delegates_without_a_frame() {
        use crate::vm::{
            PeriodicOperatorAxis, PeriodicOperatorFrame, PeriodicOperatorKind, PeriodicOperatorSite,
        };

        let mut context = VmContext::with_states(0, 1);
        context
            .try_set_integration_coefficients(IntegrationCoefficients::backward_euler(0.5).unwrap())
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);
        let value = evaluate_helper_with_session(
            442,
            0,
            0,
            0,
            [2.0, 5.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .unwrap();
        // On the first step the derivative is dIC + dt * dInput.
        let terms = [value, 0.5, 0.25, 3.0];
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 1, 0, &terms, &mut session),
            Ok(0.5)
        );

        let site = PeriodicOperatorSite {
            kind: PeriodicOperatorKind::Integral,
            slot: 0,
        };
        let mut frame = PeriodicOperatorFrame::new([site].into());
        frame.prepare(&[value], Some(0));
        session.context_mut().periodic_frame = Some(Box::new(frame));
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 1, 0, &terms, &mut session),
            Ok(1.0)
        );
        let record = &session.context().periodic_frame.as_ref().unwrap().record;
        let key = (0, PeriodicOperatorAxis::Node(3));
        assert_eq!(record.input_partials[&key], 0.5);
        assert_eq!(record.initial_condition_partials[&key], 0.25);

        // A slot packed into the operator word must not alias the integral.
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 9, 0, &terms, &mut session),
            Err(HelperError::StatefulRuntimeFailed)
        );
    }

    #[test]
    fn framed_idtmod_tangent_tracks_its_column_and_delegates_without_a_frame() {
        use crate::vm::{
            PeriodicOperatorAxis, PeriodicOperatorFrame, PeriodicOperatorKind, PeriodicOperatorSite,
        };

        let mut context = VmContext::with_states(0, 1);
        context
            .try_set_integration_coefficients(IntegrationCoefficients::backward_euler(0.5).unwrap())
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);
        let value = evaluate_helper_with_session(
            444,
            0,
            0,
            0,
            [2.0, 0.25, 1.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .unwrap();
        // Six operands, then the column: between wraps the wrapped value
        // moves with its integral, dIC + dt * dInput on the first step.
        let terms = [value, 1.0, 0.0, 0.5, 0.25, 0.0, 3.0];
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 7, 0, &terms, &mut session),
            Ok(0.5)
        );

        let site = PeriodicOperatorSite {
            kind: PeriodicOperatorKind::WrappedIntegral,
            slot: 0,
        };
        let mut frame = PeriodicOperatorFrame::new([site].into());
        frame.prepare(&[value], Some(0));
        session.context_mut().periodic_frame = Some(Box::new(frame));
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 7, 0, &terms, &mut session),
            Ok(1.0)
        );
        let record = &session.context().periodic_frame.as_ref().unwrap().record;
        let key = (0, PeriodicOperatorAxis::Node(3));
        assert_eq!(record.input_partials[&key], 0.5);
        assert!(!record.dependent_parameters[0]);
        assert!(record.initial_condition_partials.is_empty());

        // A modulus that moves marks the site, as an initial condition that
        // moves marks an `idt`'s.
        let moving = [value, 1.0, 0.0, 0.5, 0.25, 0.125, 3.0];
        assert_eq!(
            evaluate_slice_helper_with_session(485, 0, 7, 0, &moving, &mut session),
            Ok(1.0)
        );
        let record = &session.context().periodic_frame.as_ref().unwrap().record;
        assert!(record.dependent_parameters[0]);
        assert!(record.initial_condition_partials.is_empty());
    }

    #[test]
    fn stateful_integration_helper_does_not_accept_initialization_speculatively() {
        let mut context = VmContext::with_states(0, 1);
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(1.0).expect("a representable interval"),
            )
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);

        let first = evaluate_helper_with_session(
            442,
            0,
            0,
            0,
            [2.0, 10.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate first speculative idt candidate");
        assert_eq!(first.to_bits(), 12.0_f64.to_bits());
        assert!(!session.context().state_initialized[0]);
        assert_eq!(session.context().state_candidate_valid[0], 1);
        assert_eq!(session.context().state_older_candidate[0], 10.0);

        session.context_mut().begin_stateful_evaluation();
        let replacement = evaluate_helper_with_session(
            442,
            0,
            0,
            0,
            [3.0, 20.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate replacement speculative idt candidate");
        assert_eq!(replacement.to_bits(), 23.0_f64.to_bits());
        assert!(!session.context().state_initialized[0]);
        assert_eq!(session.context().state_candidate_valid[0], 1);
        assert_eq!(session.context().state_older_candidate[0], 20.0);
    }

    #[test]
    fn integration_helpers_preserve_direct_start_history_for_gear2() {
        let mut context = VmContext::with_states(0, 3);
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(0.5).expect("a representable interval"),
            )
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);

        let ddt = evaluate_helper_with_session(
            440,
            0,
            0,
            0,
            [2.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate direct-start ddt");
        let idt = evaluate_helper_with_session(
            442,
            1,
            0,
            0,
            [1.0, 0.5, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate direct-start idt");
        let idtmod = evaluate_helper_with_session(
            444,
            2,
            0,
            0,
            [1.0, 0.5, 1.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate direct-start idtmod");
        assert_eq!([ddt, idt, idtmod], [0.0, 1.0, 0.0]);
        session
            .context_mut()
            .advance_state()
            .expect("accept direct-start integration history");
        assert_eq!(session.context().state_values_older, vec![2.0, 0.5, -0.5]);

        session.context_mut().begin_stateful_evaluation();
        session
            .context_mut()
            .try_set_integration_coefficients(IntegrationCoefficients {
                active: true,
                derivative_scale: 3.0,
                previous_value_scale: 4.0,
                older_value_scale: -1.0,
                previous_derivative_scale: 0.0,
            })
            .unwrap();
        let ddt = evaluate_helper_with_session(
            440,
            0,
            0,
            0,
            [3.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Gear-2 ddt");
        let idt = evaluate_helper_with_session(
            442,
            1,
            0,
            0,
            [1.0, 0.5, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Gear-2 idt");
        let idtmod = evaluate_helper_with_session(
            444,
            2,
            0,
            0,
            [1.0, 0.5, 1.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate Gear-2 idtmod");
        assert!((ddt - 3.0).abs() <= f64::EPSILON);
        assert!((idt - 1.5).abs() <= f64::EPSILON);
        assert!((idtmod - 0.5).abs() <= f64::EPSILON);
    }

    #[test]
    fn integral_helpers_preserve_large_values_and_invalidate_failed_retries() {
        for (opcode, operands, expected) in [
            (442, [0.0, 1.0e308, 0.0, 0.0, 0.0], 1.0e308),
            (444, [0.0, 1.0e16, 1.0, -0.5, 0.0], 0.0),
            (444, [0.0, 1.0e16, 1.0, 0.25, 0.0], 1.0),
        ] {
            let mut context = VmContext::with_states(0, 1);
            context
                .try_set_integration_coefficients(
                    IntegrationCoefficients::backward_euler(0.25).unwrap(),
                )
                .unwrap();
            let mut session = WasmJitRuntimeSession::new(context);
            assert_eq!(
                evaluate_helper_with_session(opcode, 0, 0, 0, operands, &[], Some(&mut session),)
                    .unwrap(),
                expected
            );
            assert_eq!(session.context().state_candidate_valid[0], 1);
            let mut invalid = operands;
            invalid[0] = f64::NAN;
            assert_eq!(
                evaluate_helper_with_session(opcode, 0, 0, 0, invalid, &[], Some(&mut session),),
                Err(HelperError::StatefulRuntimeFailed)
            );
            assert!(session.take_error().unwrap().contains("must be finite"));
            assert_eq!(
                session.context().state_candidate_valid[0],
                crate::vm::INTEGRATION_CANDIDATE_FAILED
            );
            assert!(session.context().validate_advance_state().is_err());
            assert!(!session.context().state_initialized[0]);
        }
    }

    #[test]
    fn idtmod_helper_retains_exact_origin_through_acceptance_and_retry() {
        let mut context = VmContext::with_states(0, 1);
        context.analysis_type = 2;
        context.set_timestep(0.25);
        let mut session = WasmJitRuntimeSession::new(context);
        for (modulus, expected) in [(1.0, 0.25), (3.0, (1.0e300_f64 % 3.0) + 0.5)] {
            session.context_mut().begin_stateful_evaluation();
            for _ in 0..2 {
                assert_eq!(
                    evaluate_helper_with_session(
                        444,
                        0,
                        0,
                        0,
                        [1.0, 1.0e300, modulus, 0.0, 0.0],
                        &[],
                        Some(&mut session),
                    )
                    .unwrap(),
                    expected
                );
            }
            session.context_mut().advance_state().unwrap();
        }
        let accepted = session.context().accepted_checkpoint().unwrap();
        session.context_mut().begin_stateful_evaluation();
        assert!(
            evaluate_helper_with_session(
                444,
                0,
                0,
                0,
                [1.0, 1.0e300, 0.0, 0.0, 0.0],
                &[],
                Some(&mut session),
            )
            .is_err()
        );
        assert!(session.take_error().is_some());
        assert_eq!(
            session.context().state_values_prev,
            accepted.state_values_prev
        );
        assert_eq!(
            session.context().state_values_older,
            accepted.state_values_older
        );
        assert_eq!(
            session.context().idtmod_origins[&0].accepted.checkpoint(),
            accepted.idtmod_origins[0].1
        );
        assert!(session.context().idtmod_origins[&0].candidate.is_none());
    }

    #[test]
    fn idtmod_helper_preserves_common_branch_history_and_validation() {
        let mut context = VmContext::with_states(0, 1);
        context.state_values_prev[0] = 0.6;
        context.state_values_older[0] = 0.0;
        context.state_derivatives_prev[0] = 1.0;
        context.state_initialized[0] = true;
        context
            .try_set_integration_coefficients(
                IntegrationCoefficients::backward_euler(0.6).expect("a representable interval"),
            )
            .unwrap();
        let mut session = WasmJitRuntimeSession::new(context);

        let wrapped = evaluate_helper_with_session(
            444,
            0,
            0,
            0,
            [1.0, 0.0, 1.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate wrapped browser candidate");
        assert!((wrapped - 0.2).abs() <= 1.0e-15);
        assert_eq!(
            session.context().state_older_candidate[0].to_bits(),
            (-0.4_f64).to_bits()
        );
        session
            .context_mut()
            .advance_state()
            .expect("accept common-branch browser history");
        assert!((session.context().state_values_prev[0] - 0.2).abs() <= 1.0e-15);
        assert!((session.context().state_values_older[0] + 0.4).abs() <= 1.0e-15);

        session.context_mut().begin_stateful_evaluation();
        assert_eq!(
            evaluate_helper_with_session(
                444,
                0,
                0,
                0,
                [1.0, 0.0, 0.0, 0.0, 0.0],
                &[],
                Some(&mut session),
            ),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(session.take_error().is_some_and(|error| {
            error.contains("modulus must be finite and greater than zero")
        }));
    }

    #[test]
    fn stateful_helper_rejects_unallocated_storage_without_growing_it() {
        let mut session = WasmJitRuntimeSession::new(VmContext::default());
        assert_eq!(
            evaluate_helper_with_session(
                440,
                0,
                0,
                0,
                [1.0, 0.0, 0.0, 0.0, 0.0],
                &[],
                Some(&mut session),
            ),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(session.context().state_values.is_empty());
        assert!(
            session
                .take_error()
                .is_some_and(|error| error.contains("not fully preallocated"))
        );
    }

    #[test]
    fn browser_dispatch_freezes_comparisons_and_readbacks_only_in_a_model_session() {
        for (opcode, aux) in [(253, 1), (340, 0)] {
            assert!(!uses_runtime_session(opcode, aux, 0, 0));
            assert!(uses_runtime_session(opcode, aux, 1, 1));
            // A partial session must go through the ordinary session checks.
            assert!(uses_runtime_session(opcode, aux, 0, 1));
            assert!(uses_runtime_session(opcode, aux, 1, 0));
        }
        assert!(!uses_runtime_session(340, 1, 1, 1));
        assert!(!uses_runtime_session(250, 0, 1, 1));
        assert!(uses_runtime_session(482, 0, 0, 0));
    }

    #[test]
    fn tangent_product_helpers_validate_layout_and_keep_the_ordinary_arithmetic() {
        use crate::jit::expr::CompareOp;
        use crate::small_signal::{Replay, Seed};

        let mut session = WasmJitRuntimeSession::new(VmContext::default());
        let mut evaluate = |n, values: &[f64]| {
            evaluate_slice_helper_with_session(252, n, 0, 0, values, &mut session)
        };
        assert_eq!(evaluate(1, &[3.]), Ok(9.));
        assert_eq!(evaluate(2, &[3., 5.]), Ok(15.));
        assert_eq!(evaluate(4, &[1e300, 1e300, 1e300, 1e300]), Ok(1.));
        assert_eq!(evaluate(5, &[3., 2., 5., 4., 2.]), Ok(13.));
        assert_eq!(evaluate(2, &[1.]), Err(HelperError::InvalidOperandLayout));
        assert_eq!(
            evaluate(6, &[1.; 6]),
            Err(HelperError::InvalidOperandLayout)
        );

        // The replay suppresses a direction. It must not switch the two
        // reciprocal scales chosen for the physical tangent.
        let mut replay = Replay::default();
        for (seed, magnitude) in [(Seed::Zero, 1.), (Seed::Isolated, 0.)] {
            session.context.small_signal_tape = Some(replay.begin(seed));
            assert_eq!(
                evaluate_helper_with_session(
                    253,
                    CompareOp::Lt as i32,
                    0,
                    0,
                    [magnitude, f64::MIN_POSITIVE, 0., 0., 0.],
                    &[],
                    Some(&mut session),
                ),
                Ok(0.),
            );
            for (aux, expected) in [(0, 1.), (1, magnitude)] {
                assert_eq!(
                    evaluate_helper_with_session(
                        340,
                        aux,
                        0,
                        0,
                        [1., magnitude, 0., 0., 0.],
                        &[],
                        Some(&mut session),
                    ),
                    Ok(expected),
                );
            }
            replay.finish(session.context.small_signal_tape.as_deref_mut().unwrap());
        }
    }

    #[test]
    fn quotient_sum_helpers_validate_layout_and_require_no_session() {
        assert_eq!(
            evaluate_helper(251, 2, 0, 0, [1.6e308, 1.0, -8e307, 3.0, 2.0], &[]),
            Ok(-4e307)
        );
        let operands = [f64::MAX, f64::MAX, 1.0, 1.0, -f64::MAX, f64::MAX, 2.0];
        assert_eq!(evaluate_sum_products_div(3, 0, 0, &operands), Ok(0.5));
        for (terms, aux1, aux2) in [(-1, 0, 0), (2, 0, 0), (3, 1, 0), (3, 0, 1)] {
            assert_eq!(
                evaluate_sum_products_div(terms, aux1, aux2, &operands),
                Err(HelperError::InvalidOperandLayout)
            );
        }
        assert_eq!(
            evaluate_helper(251, 3, 0, 0, [1.0; 5], &[]),
            Err(HelperError::InvalidOperandLayout)
        );
        let at_limit = vec![1.0; WASM_JIT_MAX_SLICE_OPERANDS - 1];
        assert_eq!(
            evaluate_sum_products_div(((at_limit.len() - 1) / 2) as i32, 0, 0, &at_limit),
            Ok(((at_limit.len() - 1) / 2) as f64)
        );
        assert_eq!(
            evaluate_sum_products_div(512, 0, 0, &[1.0; 1025]),
            Err(HelperError::InvalidOperandLayout)
        );
    }

    #[test]
    fn slew_derivative_slice_helper_uses_current_primal_and_dynamic_rate_derivative() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_slew_filters(1);
        let mut session = WasmJitRuntimeSession::new(context);

        let seeded = evaluate_helper_with_session(
            424,
            0,
            0,
            0,
            [0.0, 1.0, -1.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("seed direct transient slew candidate");
        assert_eq!(seeded.to_bits(), 0.0_f64.to_bits());
        session
            .context_mut()
            .advance_state()
            .expect("accept seeded slew state");
        session.context_mut().time = 1.0;

        // The input itself has zero derivative. The rising saturated branch
        // must nevertheless retain dt*d(max_pos)/dx = 1*0.25.
        let derivative = evaluate_slice_helper_with_session(
            445,
            0,
            0,
            0,
            &[10.0, 0.0, 2.0, 0.25, -2.0, -0.25],
            &mut session,
        )
        .expect("evaluate slew derivative through browser slice helper");
        assert_eq!(derivative.to_bits(), 0.25_f64.to_bits());

        assert_eq!(
            evaluate_helper_with_session(
                445,
                0,
                0,
                0,
                [10.0, 0.0, 2.0, 0.25, -2.0],
                &[],
                Some(&mut session),
            ),
            Err(HelperError::StatefulRuntimeFailed),
            "six-operand slew derivatives must fail closed on the scalar ABI"
        );
        assert!(
            session
                .take_error()
                .is_some_and(|error| error.contains("slice helper is required"))
        );
    }

    #[test]
    fn transition_derivative_scalar_helper_is_read_only_and_branch_exact() {
        let mut context = VmContext::default();
        context.analysis_type = 2;
        context.allocate_transition_filters(1);
        let mut session = WasmJitRuntimeSession::new(context);

        let seeded = evaluate_helper_with_session(
            423,
            0,
            0,
            0,
            [1.0, 0.0, 0.0, 0.0, 0.0],
            &[],
            Some(&mut session),
        )
        .expect("seed direct transient transition candidate");
        assert_eq!(seeded.to_bits(), 1.0_f64.to_bits());
        session
            .context_mut()
            .advance_state()
            .expect("accept seeded transition state");
        session.context_mut().time = 1.0;
        let accepted = session.context().transition_filters[0].checkpoint();

        for _ in 0..2 {
            let direct = evaluate_helper_with_session(
                446,
                0,
                0,
                0,
                [1.0, 3.0, 0.0, 0.0, 0.0],
                &[],
                Some(&mut session),
            )
            .expect("evaluate unchanged instantaneous transition derivative");
            assert_eq!(direct.to_bits(), 3.0_f64.to_bits());
            assert_eq!(
                session.context().transition_filters[0].checkpoint(),
                accepted,
                "derivative evaluation must not change accepted transition history"
            );
        }

        let ramp = evaluate_helper_with_session(
            446,
            0,
            0,
            0,
            [2.0, 3.0, 0.0, 2.0, 2.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate finite transition-ramp derivative");
        assert_eq!(ramp.to_bits(), 0.0_f64.to_bits());
        assert_eq!(
            session.context().transition_filters[0].checkpoint(),
            accepted
        );

        session.context_mut().analysis_type = 3;
        let small_signal = evaluate_helper_with_session(
            446,
            0,
            0,
            0,
            [2.0, 3.0, 0.0, 2.0, 2.0],
            &[],
            Some(&mut session),
        )
        .expect("evaluate AC transition derivative");
        assert_eq!(small_signal.to_bits(), 3.0_f64.to_bits());
    }

    #[test]
    fn table_slice_checks_the_slot_count_and_partial_orders() {
        let runtime=crate::VerilogACompiler::default().compile_runtime(
            r#"module m(x,y);inout x,y;electrical x,y;analog I(x)<+$table_model(V(x),V(y),"0 0 0;0 2 0;2 0 0;2 2 4"); endmodule"#,None).unwrap();
        let mut context = VmContext::default();
        context.lookup_tables = runtime.model.lookup_tables.into();
        let mut session = WasmJitRuntimeSession::new(context);
        let inputs = &[1.25, 1.5];
        for (order, value) in [(0, 1.875), (1, 1.5), (4, 1.25), (5, 1.0)] {
            assert_eq!(
                evaluate_slice_helper_with_session(405, 0, 2, order, inputs, &mut session),
                Ok(value)
            );
        }
        for (slot, count, order) in [(1, 2, 0), (0, 3, 0), (0, 2, 16), (0, 2, -1)] {
            assert!(
                evaluate_slice_helper_with_session(405, slot, count, order, inputs, &mut session)
                    .is_err()
            );
        }
    }

    #[test]
    fn zi_slice_helper_accepts_six_operands_and_scalar_helper_rejects_it() {
        let layout = crate::codegen::ZiRuntimeLayout::unit_coefficients(0);
        let descriptor = super::super::abi::encode_zi_layout_descriptor(layout)
            .expect("unit Zi browser descriptor");
        let mut context = VmContext::default();
        context.zi_filters.push(
            crate::zfilter::ZiFilter::new(vec![1.0], vec![1.0], 1.0)
                .expect("valid placeholder Zi filter"),
        );
        let mut session = WasmJitRuntimeSession::new(context);
        let operands = [1.0, 1.0, 1.0, 0.0, 2.5, 0.0];
        assert_eq!(
            evaluate_slice_helper_with_session(421, 0, descriptor, 0, &operands, &mut session,),
            Ok(2.5)
        );
        let derivative_operands = [1.0, 1.0, 1.0, 0.0, 3.0, 0.0];
        assert_eq!(
            evaluate_slice_helper_with_session(
                429,
                0,
                descriptor,
                0,
                &derivative_operands,
                &mut session,
            ),
            Ok(3.0)
        );
        assert_eq!(session.scratch_stack.capacity(), 8);

        assert_eq!(
            evaluate_helper_with_session(421, 0, descriptor, 0, [0.0; 5], &[], Some(&mut session),),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(
            session
                .take_error()
                .is_some_and(|error| error.contains("slice helper is required"))
        );
    }

    #[test]
    fn zi_slice_helper_fails_closed_on_descriptor_and_count_mismatch() {
        let layout = crate::codegen::ZiRuntimeLayout::unit_coefficients(0);
        let descriptor = super::super::abi::encode_zi_layout_descriptor(layout)
            .expect("unit Zi browser descriptor");
        let mut context = VmContext::default();
        context.zi_filters.push(
            crate::zfilter::ZiFilter::new(vec![1.0], vec![1.0], 1.0)
                .expect("valid placeholder Zi filter"),
        );
        let mut session = WasmJitRuntimeSession::new(context);
        assert_eq!(
            evaluate_slice_helper_with_session(421, 0, descriptor, 0, &[1.0; 5], &mut session,),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(
            session
                .take_error()
                .is_some_and(|error| error.contains("requires 6 operands, received 5"))
        );
        assert_eq!(
            evaluate_slice_helper_with_session(421, 0, descriptor, 1, &[1.0; 6], &mut session,),
            Err(HelperError::StatefulRuntimeFailed)
        );
        assert!(
            session
                .take_error()
                .is_some_and(|error| error.contains("nonzero reserved metadata"))
        );
    }
}
