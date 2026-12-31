//! The boundary JIT-compiled code calls back across.
//!
//! [`EvalContext`] is the `#[repr(C)]` frame the generated code reads
//! voltages, parameters, and state through; the `rspice_*_native` functions
//! are the `extern "C"` helpers it calls for anything not worth emitting
//! inline — transcendental math and the stateful operators.
//!
//! Errors cannot propagate across this boundary as a `Result`, so helpers
//! publish the first failure into the active [`EvalContext`]. This keeps
//! nested and parallel dispatches isolated without thread-local state.
//!
//! This is an internal contract between this crate's compiler and its own
//! generated code, not a stable ABI. It may change with any release.

use rspice_veriloga_runtime::PortableMath as _;
use std::cell::UnsafeCell;

use crate::array_index::{checked_array_slot, checked_rounded_i64};
use crate::integer_runtime::{IntegerBinaryOperation, integer_binary, real_to_integer};
use crate::timing_contract::{NormalizedSlewRates, normalize_slew_rates};
use crate::vm::{IntegrationCoefficients, VmContext, idtmod_wrapped_value};

const INTEGER_DESCRIPTOR_KIND_MASK: usize = 0xff;
const INTEGER_DESCRIPTOR_PAYLOAD_SHIFT: u32 = 32;
pub(crate) const INTEGER_CAST_DESCRIPTOR: usize = 0;
const INTEGER_BINARY_DESCRIPTOR_BASE: usize = 1;
const INTEGER_SHIFT_CONST_DESCRIPTOR_BASE: usize = 16;
const INTEGER_BINARY_CONST_DESCRIPTOR_BASE: usize = 32;

/// Native callbacks whose operands are marshalled as an array, independently
/// of the target's register count. Descriptor validation is shared by allocated
/// and segmented emission on every architecture.
pub(crate) struct OperandArrayCall {
    pub(crate) count: usize,
    pub(crate) descriptor: usize,
    pub(crate) helper: unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
}

pub(crate) fn operand_array_call(
    op: super::expr::NativeOp,
) -> super::JitResult<Option<OperandArrayCall>> {
    use super::expr::NativeOp;
    let invalid = |detail: String| super::JitError::Encoding {
        model: "native".into(),
        detail: detail.into(),
    };
    if let NativeOp::TangentCompare(kind) = op {
        return Ok(Some(OperandArrayCall {
            count: 2,
            descriptor: kind as usize,
            helper: rspice_tangent_compare_native,
        }));
    }
    if let NativeOp::TangentProduct(product) = op {
        let count = product.operands();
        if crate::jit::tangent_products::from_count(count) != Some(product) {
            return Err(invalid("invalid tangent product operand count".into()));
        }
        return Ok(Some(OperandArrayCall {
            count,
            descriptor: count,
            helper: rspice_tangent_product_native,
        }));
    }
    if let NativeOp::TableGrid {
        slot,
        dimensions,
        orders,
    } = op
    {
        let count = usize::from(dimensions);
        if slot >= 1 << 27
            || !(2..=crate::codegen::grid::MAX_DIMENSIONS).contains(&count)
            || (u64::from(orders) >> (2 * count)) != 0
        {
            return Err(invalid("invalid grid slot or derivative descriptor".into()));
        }
        // 27 slot bits, 5 count bits and 16 two-bit derivative orders.
        // The helper obtains its operand count from this same descriptor.
        let packed = (u64::from(orders) << 32) | (u64::from(dimensions) << 27) | (slot as u64);
        let descriptor = usize::try_from(packed)
            .map_err(|_| invalid("grid requires a 64-bit native descriptor".into()))?;
        return Ok(Some(OperandArrayCall {
            count,
            descriptor,
            helper: table_grid_native,
        }));
    }
    if let NativeOp::SpiceCall(call) = op {
        if !call.passes_an_operand_array() {
            return Ok(None);
        }
        return Ok(Some(OperandArrayCall {
            count: call.arity(),
            descriptor: call.descriptor(),
            helper: crate::jit::spice::native::operand_array_helper,
        }));
    }
    if matches!(op, NativeOp::RecordAnalogCounter) {
        return Ok(Some(OperandArrayCall {
            count: 4,
            descriptor: 0,
            helper: record_analog_counter_native,
        }));
    }
    if let NativeOp::SystemCall { site, operands } = op {
        return Ok(Some(OperandArrayCall {
            count: usize::from(operands),
            descriptor: system_descriptor(site, u32::from(operands))
                .ok_or_else(|| invalid("system function site does not fit a descriptor".into()))?,
            helper: rspice_system_call_native,
        }));
    }
    if let NativeOp::SystemOutput { site, index } = op {
        return Ok(Some(OperandArrayCall {
            count: 1,
            descriptor: system_descriptor(site, index).ok_or_else(|| {
                invalid("system function output does not fit a descriptor".into())
            })?,
            helper: rspice_system_output_native,
        }));
    }
    if matches!(op, NativeOp::LoadEvaluationStateDyn) {
        return Ok(Some(OperandArrayCall {
            count: 1,
            descriptor: 0,
            helper: rspice_evaluation_state_dynamic_native,
        }));
    }
    if let NativeOp::LoadEvaluationState(index) = op {
        return Ok(Some(OperandArrayCall {
            count: 0,
            descriptor: index,
            helper: rspice_evaluation_state_native,
        }));
    }
    if let NativeOp::AnalogOutput {
        site,
        kind,
        arguments,
    } = op
    {
        return Ok(Some(OperandArrayCall {
            count: arguments,
            descriptor: analog_output_descriptor(site, kind, arguments)
                .ok_or_else(|| invalid("analog output task has too many operands".into()))?,
            helper: rspice_output_operands_native,
        }));
    }
    if matches!(
        op,
        NativeOp::AnalogTasksEnabled | NativeOp::AnalogTaskGuard | NativeOp::AnalogFinish(_)
    ) {
        let (count, descriptor, helper) = match op {
            NativeOp::AnalogTasksEnabled => (
                0,
                0,
                rspice_tasks_enabled_operands_native
                    as unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
            ),
            NativeOp::AnalogTaskGuard => (
                1,
                0,
                rspice_task_guard_operands_native
                    as unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
            ),
            NativeOp::AnalogFinish(site) => (
                1,
                site as usize,
                rspice_finish_operands_native
                    as unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
            ),
            _ => unreachable!("matched analog task operation"),
        };
        return Ok(Some(OperandArrayCall {
            count,
            descriptor,
            helper,
        }));
    }
    if let NativeOp::LoadSimParamValue(parameter) | NativeOp::LoadSimParamPresent(parameter) = op {
        return Ok(Some(OperandArrayCall {
            count: 0,
            descriptor: (parameter as usize) * 2
                + usize::from(matches!(op, NativeOp::LoadSimParamPresent(_))),
            helper: rspice_simparam_native,
        }));
    }
    let (layout, helper) = match op {
        NativeOp::ZiState(layout) => (
            layout,
            rspice_zi_step_native
                as unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
        ),
        NativeOp::ZiStateDerivative(layout) => (
            layout,
            rspice_zi_derivative_native
                as unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64,
        ),
        NativeOp::SumProductsDiv(terms) => {
            let count = terms
                .checked_mul(2)
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| invalid("sum-products quotient operand count overflow".into()))?;
            return Ok(Some(OperandArrayCall {
                count,
                descriptor: terms,
                helper: rspice_sum_products_div_native,
            }));
        }
        _ => return Ok(None),
    };
    let count = layout
        .validate_operand_budget()
        .map_err(|error| invalid(error.to_string()))?;
    let descriptor = layout
        .native_descriptor()
        .ok_or_else(|| invalid("Zi runtime layout exceeds native descriptor limits".into()))?;
    Ok(Some(OperandArrayCall {
        count,
        descriptor,
        helper,
    }))
}

// The operand-array ABI is shared by allocated and segmented machine code.
// A task-enabled query reads only the active dispatch; the other two operations
// receive their validated single operand and reuse the existing journal helpers.
unsafe extern "C" fn rspice_tasks_enabled_operands_native(
    _operands: *const f64,
    ctx: *const EvalContext,
    _site: usize,
) -> f64 {
    // SAFETY: the dispatch owns this frame throughout the call.
    f64::from(unsafe { ctx.as_ref() }.is_some_and(|ctx| !ctx.analog_effects.is_null()))
}

unsafe extern "C" fn rspice_task_guard_operands_native(
    operands: *const f64,
    ctx: *const EvalContext,
    site: usize,
) -> f64 {
    // SAFETY: the validated instruction marshals one operand and a live frame.
    unsafe { rspice_task_guard_native(*operands, ctx, site) }
}

unsafe extern "C" fn rspice_finish_operands_native(
    operands: *const f64,
    ctx: *const EvalContext,
    site: usize,
) -> f64 {
    // SAFETY: the validated instruction marshals one operand and a live frame.
    unsafe { rspice_finish_native(*operands, ctx, site) }
}

/// A system-function descriptor: the site in the low 32 bits, then the
/// operand count or the output index.
fn system_descriptor(site: u32, detail: u32) -> Option<usize> {
    usize::try_from(u64::from(site) | (u64::from(detail) << 32)).ok()
}

/// Call the value-returning system function the descriptor names.
///
/// # Safety
/// `operands` holds the descriptor's operand count of f64s and `ctx` is the
/// live frame of the dispatch.
unsafe extern "C" fn rspice_system_call_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return f64::NAN;
    };
    let descriptor = descriptor as u64;
    let site = descriptor as u32;
    let count = (descriptor >> 32) as usize;
    let Some(state) = (unsafe { ctx.analog_system.as_mut() }).and_then(|slot| slot.as_deref_mut())
    else {
        set_native_context_error(ctx, format!("the model has no system-function site {site}"));
        return f64::NAN;
    };
    let files = unsafe { ctx.analog_files.as_mut() }.and_then(Option::as_mut);
    // SAFETY: the validated instruction marshals `count` operands.
    let values = if count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(operands, count) }
    };
    match state.call(files, site, values) {
        Ok(value) => value,
        Err(error) => {
            set_native_context_error(ctx, error);
            f64::NAN
        }
    }
}

/// Output the descriptor's index of the latest call at its site, or the
/// target's own value, the one operand.
///
/// # Safety
/// `operands` holds one f64 and `ctx` is the live frame of the dispatch.
unsafe extern "C" fn rspice_system_output_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    // SAFETY: the validated instruction marshals one operand.
    let fallback = unsafe { *operands };
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return fallback;
    };
    let descriptor = descriptor as u64;
    match unsafe { ctx.analog_system.as_ref() }.and_then(|slot| slot.as_deref()) {
        Some(state) => state.output(descriptor as u32, (descriptor >> 32) as usize, fallback),
        None => fallback,
    }
}

/// An output task's descriptor: the site in the low 32 bits, then the kind's
/// code, then the operand count.
fn analog_output_descriptor(
    site: u32,
    kind: rspice_veriloga_runtime::AnalogTaskKind,
    arguments: usize,
) -> Option<usize> {
    let arguments = u16::try_from(arguments).ok()?;
    usize::try_from(u64::from(site) | (u64::from(kind.code()) << 32) | (u64::from(arguments) << 40))
        .ok()
}

unsafe extern "C" fn rspice_output_operands_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return f64::NAN;
    };
    let Some(slot) = (unsafe { ctx.analog_effects.as_mut() }) else {
        return 0.0;
    };
    let descriptor = descriptor as u64;
    let site = descriptor as u32;
    let count = ((descriptor >> 40) & 0xffff) as usize;
    let Some(kind) = rspice_veriloga_runtime::AnalogTaskKind::from_code((descriptor >> 32) & 0xff)
    else {
        ctx.record_runtime_error("analog output task descriptor names no task");
        return f64::NAN;
    };
    // SAFETY: the validated instruction marshals `count` operands.
    let values = if count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(operands, count) }
    };
    // SAFETY: the frame's file table lives as long as the frame.
    let files = unsafe { ctx.analog_files.as_mut() }.and_then(Option::as_mut);
    rspice_veriloga_runtime::queue_file_task(files, kind, values);
    if let Err(error) = slot
        .get_or_insert_with(Default::default)
        .record_values(kind, site, ctx.time, values)
    {
        ctx.record_runtime_error(format!("{kind:?}: {error}"));
        return f64::NAN;
    }
    0.0
}

/// Query the simulator environment without evaluating a model fallback.
///
/// # Safety
/// `ctx` and its simulation-parameter pointer must remain readable throughout
/// the call. The zero-operand instruction never dereferences `operands`.
unsafe extern "C" fn rspice_simparam_native(
    _operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    // SAFETY: live frames satisfy the native dispatch contract above.
    let Some(context) = (unsafe { ctx.as_ref() }) else {
        return 0.0;
    };
    let Some(parameter) = rspice_veriloga_runtime::SimulationParameter::ALL.get(descriptor >> 1)
    else {
        set_native_context_error(context, "invalid simulation parameter descriptor");
        return 0.0;
    };
    // SAFETY: the owning VM keeps its parameter store alive during dispatch.
    let Some(parameters) = (unsafe { context.simulation_parameters.as_ref() }) else {
        set_native_context_error(context, "simulation parameter store is unavailable");
        return 0.0;
    };
    let value = parameters.get_parameter(*parameter);
    if descriptor & 1 != 0 {
        return f64::from(value.is_some());
    }
    value.unwrap_or_else(|| {
        set_native_context_error(
            context,
            format!(
                "simulation parameter '{}' is unavailable and has no fallback",
                parameter.name()
            ),
        );
        0.0
    })
}

/// Read one immutable procedural input without consulting candidate variables.
///
/// # Safety
/// `ctx` must be a live native dispatch frame. Its evaluation-state buffer is
/// borrowed from the VM and must stay readable throughout synchronous dispatch.
unsafe extern "C" fn rspice_evaluation_state_native(
    _operands: *const f64,
    ctx: *const EvalContext,
    index: usize,
) -> f64 {
    // SAFETY: the caller supplies the live frame described above.
    let Some(context) = (unsafe { ctx.as_ref() }) else {
        return 0.0;
    };
    if context.evaluation_state_inputs.is_null() || index >= context.evaluation_state_inputs_len {
        set_native_context_error(context, "procedural evaluation-state input is unavailable");
        return 0.0;
    }
    // SAFETY: the frame's storage contract and the bounds check cover this read.
    unsafe { *context.evaluation_state_inputs.add(index) }
}

/// # Safety
/// `operands` supplies one f64 and `ctx` obeys the scalar snapshot-read contract.
unsafe extern "C" fn rspice_evaluation_state_dynamic_native(
    operands: *const f64,
    ctx: *const EvalContext,
    _descriptor: usize,
) -> f64 {
    let Some(context) = (unsafe { ctx.as_ref() }) else {
        return 0.0;
    };
    let Some(&raw) = (unsafe { operands.as_ref() }) else {
        set_native_context_error(context, "procedural evaluation-state index is unavailable");
        return 0.0;
    };
    if !raw.is_finite()
        || raw < 0.0
        || raw.fract() != 0.0
        || raw >= context.evaluation_state_inputs_len as f64
    {
        set_native_context_error(
            context,
            "procedural evaluation-state index is outside input storage",
        );
        return 0.0;
    }
    // SAFETY: the checked index and the frame satisfy the scalar helper contract.
    unsafe { rspice_evaluation_state_native(std::ptr::null(), ctx, raw as usize) }
}

pub(crate) static DEFAULT_SIMULATION_PARAMETERS:
    rspice_veriloga_runtime::GeneratedSimulationParameters =
    rspice_veriloga_runtime::GeneratedSimulationParameters::new();

fn integration_coefficients(ctx: &EvalContext) -> IntegrationCoefficients {
    IntegrationCoefficients {
        active: ctx.integration_active != 0,
        derivative_scale: ctx.integration_derivative_scale,
        previous_value_scale: ctx.integration_previous_value_scale,
        older_value_scale: ctx.integration_older_value_scale,
        previous_derivative_scale: ctx.integration_previous_derivative_scale,
    }
}

/// The coefficients of the `ddt` record `slot`, where it is off the rule the
/// context's own fields hold.
#[inline]
fn own_ddt_coefficients(ctx: &EvalContext, slot: usize) -> Option<&IntegrationCoefficients> {
    // The owning VM lends the records for the synchronous native call.
    unsafe { ctx.gear_derivatives.as_ref() }.and_then(|own| own.of(slot))
}

fn state_integration_coefficients(ctx: &EvalContext) -> IntegrationCoefficients {
    // The owning VM lends this stable field for the synchronous native call.
    unsafe { ctx.state_integration.as_ref() }
        .copied()
        .unwrap_or_else(|| integration_coefficients(ctx))
}

/// Native twin of the interpreter's `event_integer_operand`.
///
/// The bool is the producer's classification: true when the refusal is a
/// property of this iterate (a non-finite operand) and false when it fails the
/// same way at every point.
fn event_integer_operand(name: &str, value: f64) -> Result<i32, (bool, String)> {
    let converted = real_to_integer(value).map_err(|error| {
        (
            error.is_non_finite_operand(),
            format!("{name} integer conversion failed: {error}"),
        )
    })?;
    if f64::from(converted) != value {
        return Err((
            false,
            format!("{name} must evaluate to an integer, got {value}"),
        ));
    }
    Ok(converted)
}

/// Validate two operands supplied by a checked-derivative native instruction.
///
/// # Safety
/// `operands` must contain two readable f64 values and `ctx` must be a live,
/// exclusively dispatched evaluation frame, as for the other operand helpers.
#[unsafe(export_name = "rspice_checked_value_native")]
pub unsafe extern "C" fn rspice_checked_value_native(
    operands: *const f64,
    ctx: *const EvalContext,
    tangent: usize,
) -> f64 {
    if operands.is_null() {
        set_native_context_error_ptr(ctx, "checked derivative received null operands");
        return 0.0;
    }
    // SAFETY: the instruction supplies the two operands required by this ABI.
    let (primal, derivative) = unsafe { (*operands, *operands.add(1)) };
    match rspice_veriloga_runtime::checked_derivative_value(primal, derivative) {
        Ok(value) => {
            // SAFETY: the dispatch owns this frame and the tape for the
            // duration of the helper. Normal loads have no tape installed.
            if tangent == 0
                && let Some(ctx) = unsafe { ctx.as_ref() }
                && let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) }
            {
                return tape.readback(value);
            }
            value
        }
        // A non-finite operand or derivative belongs to this iterate, as the
        // interpreter's `InvalidNumericResult` says: the Newton trial fails
        // and the solver may retry, rather than the analysis stopping.
        Err(reason) => {
            set_native_context_classified_ptr(ctx, true, reason);
            0.0
        }
    }
}

/// Validate the two scalar lanes of a discrete numeric read.
///
/// # Safety
/// `operands` contains two readable f64 values and `ctx` is a live exclusively
/// dispatched frame, as for the other operand helpers.
#[unsafe(export_name = "rspice_discrete_value_native")]
pub unsafe extern "C" fn rspice_discrete_value_native(
    operands: *const f64,
    ctx: *const EvalContext,
    _descriptor: usize,
) -> f64 {
    if operands.is_null() {
        set_native_context_error_ptr(ctx, "discrete read received null operands");
        return 0.0;
    }
    // SAFETY: generated call sites supply both scalar operands.
    let (validity, value) = unsafe { (*operands, *operands.add(1)) };
    match rspice_veriloga_runtime::checked_discrete_value(validity, value) {
        Ok(value) => value,
        Err(reason) => {
            set_native_context_error_ptr(ctx, reason);
            0.0
        }
    }
}

pub(crate) fn integer_binary_descriptor(operation: IntegerBinaryOperation) -> usize {
    INTEGER_BINARY_DESCRIPTOR_BASE + integer_operation_code(operation)
}

pub(crate) fn integer_shift_const_descriptor(
    operation: IntegerBinaryOperation,
    count: u8,
) -> usize {
    INTEGER_SHIFT_CONST_DESCRIPTOR_BASE
        + integer_operation_code(operation)
        + (usize::from(count) << 8)
}

pub(crate) fn integer_binary_const_descriptor(
    operation: IntegerBinaryOperation,
    value: i64,
) -> Option<usize> {
    let value = i32::try_from(value).ok()?;
    Some(
        INTEGER_BINARY_CONST_DESCRIPTOR_BASE
            + integer_operation_code(operation)
            + ((value as u32 as usize) << INTEGER_DESCRIPTOR_PAYLOAD_SHIFT),
    )
}

fn integer_operation_code(operation: IntegerBinaryOperation) -> usize {
    match operation {
        IntegerBinaryOperation::Shl => 0,
        IntegerBinaryOperation::Shr => 1,
        IntegerBinaryOperation::BitAnd => 2,
        IntegerBinaryOperation::BitOr => 3,
        IntegerBinaryOperation::BitXor => 4,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Add,
        ) => 5,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Sub,
        ) => 6,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mul,
        ) => 7,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Div,
        ) => 8,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mod,
        ) => 9,
        IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Pow,
        ) => 10,
    }
}

fn integer_operation_from_code(code: usize) -> Option<IntegerBinaryOperation> {
    match code {
        0 => Some(IntegerBinaryOperation::Shl),
        1 => Some(IntegerBinaryOperation::Shr),
        2 => Some(IntegerBinaryOperation::BitAnd),
        3 => Some(IntegerBinaryOperation::BitOr),
        4 => Some(IntegerBinaryOperation::BitXor),
        5 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Add,
        )),
        6 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Sub,
        )),
        7 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mul,
        )),
        8 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Div,
        )),
        9 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Mod,
        )),
        10 => Some(IntegerBinaryOperation::Arithmetic(
            crate::integer_runtime::IntegerArithmeticOperation::Pow,
        )),
        _ => None,
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeRuntimeErrorKind {
    NativeJit,
    InvalidNumericResult,
    /// The run's abort hook stopped a loop.
    Aborted,
}

pub(crate) struct NativeRuntimeError {
    pub(crate) kind: NativeRuntimeErrorKind,
    pub(crate) message: String,
    /// The stamp index of the contribution that evaluated to a non-finite
    /// value, which the device can name by its source.
    pub(crate) contribution: Option<usize>,
}

/// Per-dispatch failure state owned by one [`EvalContext`].
///
/// JIT code reads only `failed`; Rust helpers own the diagnostic payload.
/// The status is intentionally not `Sync`: one evaluation frame may be used
/// by only one native dispatch at a time.
#[repr(C)]
pub struct NativeRuntimeStatus {
    failed: UnsafeCell<u8>,
    kind: UnsafeCell<NativeRuntimeErrorKind>,
    /// One more than the failing contribution's stamp index, zero for none.
    /// It sits in the padding before `message`, so the layout is unchanged.
    contribution: UnsafeCell<u32>,
    message: UnsafeCell<Option<String>>,
}

impl Default for NativeRuntimeStatus {
    fn default() -> Self {
        Self {
            failed: UnsafeCell::new(0),
            kind: UnsafeCell::new(NativeRuntimeErrorKind::NativeJit),
            contribution: UnsafeCell::new(0),
            message: UnsafeCell::new(None),
        }
    }
}

impl NativeRuntimeStatus {
    fn record(&self, kind: NativeRuntimeErrorKind, message: impl Into<String>) {
        self.record_contribution(kind, None, message);
    }

    fn record_contribution(
        &self,
        kind: NativeRuntimeErrorKind,
        contribution: Option<usize>,
        message: impl Into<String>,
    ) {
        // Safety: EvalContext's contract requires exclusive dispatch access.
        // Helpers execute synchronously on that dispatching thread.
        unsafe {
            let slot = &mut *self.message.get();
            if slot.is_none() {
                *self.kind.get() = kind;
                *self.contribution.get() = contribution
                    .and_then(|index| u32::try_from(index).ok()?.checked_add(1))
                    .unwrap_or(0);
                *slot = Some(message.into());
                *self.failed.get() = 1;
            }
        }
    }

    pub(crate) fn take(&self) -> Option<NativeRuntimeError> {
        // Safety: the dispatch contract grants exclusive access while the
        // status is cleared or drained.
        unsafe {
            *self.failed.get() = 0;
            let contribution = std::mem::take(&mut *self.contribution.get());
            (&mut *self.message.get())
                .take()
                .map(|message| NativeRuntimeError {
                    kind: *self.kind.get(),
                    message,
                    contribution: contribution
                        .checked_sub(1)
                        .and_then(|index| usize::try_from(index).ok()),
                })
        }
    }

    pub(crate) fn clear(&self) {
        let _ = self.take();
    }

    /// Mark the dispatch failed without a diagnostic: a compiled SPICE
    /// expression's caller reads only that it failed.
    pub(crate) fn mark_failed(&self) {
        // Safety: EvalContext's contract requires exclusive dispatch access.
        unsafe { *self.failed.get() = 1 };
    }

    /// Whether a helper marked the dispatch failed.
    pub(crate) fn failed(&self) -> bool {
        // Safety: as for `mark_failed`.
        unsafe { *self.failed.get() != 0 }
    }

    pub(crate) fn failed_offset() -> usize {
        std::mem::offset_of!(Self, failed)
    }
}

/// Evaluation context passed to JIT-compiled functions.
#[repr(C)]
pub struct EvalContext {
    /// Terminal voltages array
    pub voltages: *const f64,
    /// Internal node voltages
    pub internal_voltages: *const f64,
    /// Parameter values
    pub params: *const f64,
    /// Flattened current matrix over terminals plus the global reference.
    pub branch_currents: *const f64,
    /// Length of `branch_currents` buffer
    pub branch_currents_len: usize,
    /// Sequentially evaluated contribution currents for current-probe reads
    pub currents: *const f64,
    /// Length of `currents` buffer
    pub currents_len: usize,
    /// Number of terminals in the device
    pub num_terminals: usize,
    /// Whether each external terminal was explicitly connected.
    pub port_connected: *const u8,
    /// Length of `port_connected`.
    pub port_connected_len: usize,
    /// Temperature in Kelvin
    pub temperature: f64,
    /// Simulation time
    pub time: f64,
    /// Time step (for transient)
    pub timestep: f64,
    /// Previous state values (for ddt/idt)
    pub state_prev: *const f64,
    /// Current state values, written by ddt/idt operators (sized by the
    /// device's preallocation scan; null only when no program holds state)
    pub state_values: *mut f64,
    /// Per-state initialized flags used by stateful operators such as $limit.
    pub state_initialized: *mut u8,
    /// Length of `state_initialized`.
    pub state_initialized_len: usize,
    /// Lookup tables pointer (for $table_model)
    /// Points to a slice of LookupTable structs
    pub lookup_tables: *const crate::codegen::LookupTable,
    /// Number of lookup tables
    pub lookup_tables_len: usize,
    /// Laplace state-space filters (mutable for step())
    pub laplace_filters: *mut crate::laplace::StateSpaceFilter,
    /// Number of Laplace filters
    pub laplace_filters_len: usize,
    /// Whether each parameter was explicitly given (one byte per
    /// parameter, same length as `params`)
    pub param_given: *const u8,
    /// Length of `param_given`.
    pub param_given_len: usize,
    /// Branch-current unknown values of potential contributions (sized to
    /// the model's branch unknown count)
    pub branch_unknowns: *const f64,
    /// Analysis type code (0=dc, 1=ac, 2=tran, 3=noise, 4=ic), matching
    /// `VmContext::analysis_type`
    pub analysis_type: u8,
    /// Solver phase, independent of the physical analysis and step flags.
    pub analysis_phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    /// Instance multiplicity ($mfactor)
    pub multiplicity: f64,
    /// Z-domain sampled-data filters (mutable for candidate eval())
    pub zi_filters: *mut crate::zfilter::ZiFilter,
    /// Number of Z-domain filters
    pub zi_filters_len: usize,
    /// Transition filters (mutable for transition(...) evaluation)
    pub transition_filters: *mut crate::vm::TransitionFilter,
    /// Number of transition filters
    pub transition_filters_len: usize,
    /// Slew-rate filters (mutable for slew(...) evaluation)
    pub slew_filters: *mut crate::vm::SlewFilter,
    /// Number of slew-rate filters
    pub slew_filters_len: usize,
    /// Delay buffers (mutable for absdelay(...) evaluation)
    pub delay_buffers: *mut crate::vm::DelayBuffer,
    /// Number of delay buffers
    pub delay_buffers_len: usize,
    /// Cross detectors (mutable for cross(...) evaluation)
    pub cross_detectors: *mut crate::vm::CrossDetector,
    /// Number of cross detectors
    pub cross_detectors_len: usize,
    /// Length of `state_prev`.
    pub state_prev_len: usize,
    /// Length of `state_values`.
    pub state_values_len: usize,
    /// Earliest absolute timer event requested by native evaluation.
    pub timer_event_bound: *mut f64,
    /// Nonzero at the first point of the current analysis.
    pub analysis_initial_step: u8,
    /// Nonzero at the final point of the current analysis.
    pub analysis_final_step: u8,
    /// State values from two accepted points ago.
    pub state_older: *const f64,
    /// Length of `state_older`.
    pub state_older_len: usize,
    /// Candidate derivative/input values for the current point.
    pub state_derivatives: *mut f64,
    /// Length of `state_derivatives`.
    pub state_derivatives_len: usize,
    /// Derivative/input values from the previous accepted point.
    pub state_derivatives_prev: *const f64,
    /// Length of `state_derivatives_prev`.
    pub state_derivatives_prev_len: usize,
    /// Current-value coefficient in the solver's derivative formula.
    pub integration_derivative_scale: f64,
    /// Previous-value coefficient in the solver's derivative formula.
    pub integration_previous_value_scale: f64,
    /// Older-value coefficient in the solver's derivative formula.
    pub integration_older_value_scale: f64,
    /// Previous-derivative coefficient in the solver's derivative formula.
    pub integration_previous_derivative_scale: f64,
    /// Nonzero when transient integration is active.
    pub integration_active: u8,
    /// Per-evaluation convergence flag set when a named limiter changes its
    /// oriented proposal. Required when `limiting_enabled` is nonzero.
    pub limiter_active: *mut u8,
    /// Nonzero only for limited Newton assembly. Probe and small-signal
    /// evaluation bypass limiter history entirely.
    pub limiting_enabled: u8,
    /// Failure state for this dispatch. This must not be shared by concurrent
    /// native calls.
    #[doc(hidden)]
    pub runtime_status: NativeRuntimeStatus,
    /// Per-slot integration candidate or limiter history status, managed by
    /// the runtime helpers and owning `VmContext`.
    pub state_candidate_valid: *mut u8,
    /// Length of `state_candidate_valid`.
    pub state_candidate_valid_len: usize,
    /// Per-state older-history lane proposed by the current integration
    /// evaluation and consumed only when the owning VM accepts the point.
    /// Limiter slots use this lane to pin the previous Newton value instead.
    pub state_older_candidate: *mut f64,
    /// Length of `state_older_candidate`.
    pub state_older_candidate_len: usize,
    /// Per-evaluation slot array a CFG prelude publishes its shared values
    /// into, and every entry built against that prelude reads.
    ///
    /// Sized by the plan, not by the module: it holds one double per distinct
    /// entry output the prelude computes. Null and zero-length for a plan
    /// with no prelude, which is every plan the shipped route builds.
    pub prelude_slots: *mut f64,
    /// Length of `prelude_slots`.
    pub prelude_slots_len: usize,
    /// Exclusive journal slot for this dispatch, or null for observations.
    /// The slot is lazy; numerical models never allocate task storage.
    pub analog_effects: *mut Option<Box<rspice_veriloga_runtime::AnalogEffectJournal>>,
    /// Simulator-owned numeric queries, borrowed for the duration of dispatch.
    pub simulation_parameters: *const rspice_veriloga_runtime::GeneratedSimulationParameters,
    /// Observe static DAE terms while retaining the physical analysis code.
    /// Appended so all existing generated-code field offsets stay unchanged.
    pub static_dae_probe: u8,
    /// Exclusive circular-integrator history, borrowed from the owning VM.
    pub idtmod_origins: *mut std::collections::BTreeMap<usize, crate::vm::IdtModState>,
    /// Borrowed internal-state companion for this dispatch. Null uses the
    /// derivative fields above, preserving single-rule helper callers.
    pub state_integration: *const IntegrationCoefficients,
    /// Procedural values pinned at numerical-evaluation entry. Assignment and
    /// observation passes cannot change this input by publishing a candidate.
    pub evaluation_state_inputs: *const f64,
    pub evaluation_state_inputs_len: usize,
    /// Exclusive assignment journal, null for observations and ordinary models.
    /// Appended to preserve all preceding native field offsets.
    pub analog_occurrences: *mut crate::analog_occurrences::AnalogOccurrenceJournal,
    /// The evaluation's analog-event deferral byte
    /// ([`crate::vm::VmContext::gate_analog_event`]); null fires in place.
    /// Appended to preserve all preceding native field offsets.
    pub event_deferral: *mut u8,
    /// The instance's system-function state and open files, which a
    /// `$random` or a `$fscanf` reads and advances. Appended to preserve all
    /// preceding native field offsets.
    pub analog_system: *mut Option<Box<rspice_veriloga_runtime::AnalogSystemState>>,
    pub analog_files: *mut Option<Box<dyn rspice_veriloga_runtime::AnalogFileTable>>,
    /// k/q for `$vt`: the pair the run's dialect gives Verilog-A. Appended
    /// to preserve all preceding native field offsets.
    pub thermal_voltage_per_kelvin: f64,
    /// The small-signal tape the operator helpers cut against, or null.
    /// Appended to preserve all preceding native field offsets.
    pub small_signal_tape: *mut crate::small_signal::SmallSignalTape,
    /// The periodic operator frame a periodic solver evaluates under, or
    /// null: each site it lists records its input and returns the output the
    /// frame supplies (see [`crate::vm::PeriodicOperatorFrame`]). Appended to
    /// preserve all preceding native field offsets.
    pub(crate) periodic_frame: *mut crate::vm::PeriodicOperatorFrame,
    /// The record of the `ddt` operands' derivatives a transient step's
    /// Newton load keeps, or null in any other evaluation (see
    /// [`crate::vm::ChargeLedger`]). Appended to preserve all preceding native
    /// field offsets.
    pub(crate) charge_ledger: *mut crate::vm::ChargeLedger,
    /// The `ddt` records that take a rule of their own in this evaluation, or
    /// null where every one takes the rule of the fields above. The `ddt`
    /// helpers read it for the record they are called for. Appended to
    /// preserve all preceding native field offsets.
    pub(crate) gear_derivatives: *const crate::vm::GearDerivatives,
    /// The accepted timer endpoint. Appended to preserve all preceding
    /// generated-code field offsets.
    pub(crate) timer_accepted_time: f64,
    /// Left-limit timer firings borrowed for this dispatch. Null for
    /// standalone calls without a deferred event pass.
    pub(crate) timer_firings: *mut crate::vm::TimerFirings,
}

// Operands are generated by the assignment planner; the pointer is borrowed
// exclusively from the device for this dispatch and null during observations.
unsafe extern "C" fn record_analog_counter_native(
    operands: *const f64,
    ctx: *const EvalContext,
    _: usize,
) -> f64 {
    let Some(context) = (unsafe { ctx.as_ref() }) else {
        return 0.0;
    };
    if operands.is_null() {
        set_native_context_error(context, "analog occurrence has no operands");
        return 0.0;
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, 4) };
    let value = operands[0];
    if let Some(journal) = unsafe { context.analog_occurrences.as_mut() } {
        let slot = operands[1];
        if !slot.is_finite() || slot.fract() != 0.0 || slot < 0.0 || slot >= usize::MAX as f64 {
            set_native_context_error(context, "analog occurrence slot is invalid");
        } else if let Err(error) = crate::analog_occurrences::AnalogOccurrenceSource::from_operands(
            operands[2],
            operands[3],
        )
        .and_then(|source| journal.record(slot as usize, value, source))
        {
            set_native_context_error(context, error.to_string());
        }
    }
    value
}

impl EvalContext {
    /// Build a native evaluation-context snapshot over the VM context.
    /// Raw pointers only — rebuild it after anything that may reallocate
    /// the underlying vectors.
    pub(crate) fn from_vm_context(context: &mut VmContext) -> Self {
        let integration = context.integration_coefficients();
        Self {
            voltages: context.voltages.as_ptr(),
            internal_voltages: context.internal_voltages.as_ptr(),
            params: context.parameters.as_ptr(),
            branch_currents: context.terminal_pair_currents_ptr(),
            branch_currents_len: context.terminal_pair_currents_len(),
            currents: context.currents.as_mut_ptr() as *const f64,
            currents_len: context.currents.len(),
            num_terminals: context.terminal_count(),
            port_connected: context.port_connected.as_ptr(),
            port_connected_len: context.port_connected.len(),
            temperature: context.temperature,
            thermal_voltage_per_kelvin: context.thermal_voltage_per_kelvin,
            time: context.time,
            timestep: context.timestep(),
            // Pass null for empty vecs - as_ptr() on empty vec gives dangling non-null pointer
            state_prev: if context.state_values_prev.is_empty() {
                std::ptr::null()
            } else {
                context.state_values_prev.as_ptr()
            },
            state_values: if context.state_values.is_empty() {
                std::ptr::null_mut()
            } else {
                context.state_values.as_mut_ptr()
            },
            state_initialized: if context.state_initialized.is_empty() {
                std::ptr::null_mut()
            } else {
                context.state_initialized.as_mut_ptr() as *mut u8
            },
            state_initialized_len: context.state_initialized.len(),
            lookup_tables: if context.lookup_tables.is_empty() {
                std::ptr::null()
            } else {
                context.lookup_tables.as_ptr()
            },
            lookup_tables_len: context.lookup_tables.len(),
            laplace_filters: if context.laplace_filters.is_empty() {
                std::ptr::null_mut()
            } else {
                context.laplace_filters.as_mut_ptr()
            },
            laplace_filters_len: context.laplace_filters.len(),
            param_given: context.param_given.as_ptr(),
            param_given_len: context.param_given.len(),
            branch_unknowns: if context.branch_current_values.is_empty() {
                std::ptr::null()
            } else {
                context.branch_current_values.as_ptr()
            },
            analysis_type: context.analysis_type,
            analysis_phase: context.analysis_phase,
            multiplicity: context.multiplicity,
            zi_filters: if context.zi_filters.is_empty() {
                std::ptr::null_mut()
            } else {
                context.zi_filters.as_mut_ptr()
            },
            zi_filters_len: context.zi_filters.len(),
            transition_filters: if context.transition_filters.is_empty() {
                std::ptr::null_mut()
            } else {
                context.transition_filters.as_mut_ptr()
            },
            transition_filters_len: context.transition_filters.len(),
            slew_filters: if context.slew_filters.is_empty() {
                std::ptr::null_mut()
            } else {
                context.slew_filters.as_mut_ptr()
            },
            slew_filters_len: context.slew_filters.len(),
            delay_buffers: if context.delay_buffers.is_empty() {
                std::ptr::null_mut()
            } else {
                context.delay_buffers.as_mut_ptr()
            },
            delay_buffers_len: context.delay_buffers.len(),
            cross_detectors: if context.cross_detectors.is_empty() {
                std::ptr::null_mut()
            } else {
                context.cross_detectors.as_mut_ptr()
            },
            cross_detectors_len: context.cross_detectors.len(),
            state_prev_len: context.state_values_prev.len(),
            state_values_len: context.state_values.len(),
            timer_event_bound: &mut context.timer_event_bound,
            timer_accepted_time: context.timer_accepted_time,
            timer_firings: &mut context.timer_firings,
            analysis_initial_step: u8::from(context.analysis_initial_step),
            analysis_final_step: u8::from(context.analysis_final_step),
            state_older: context.state_values_older.as_ptr(),
            state_older_len: context.state_values_older.len(),
            state_derivatives: context.state_derivatives.as_mut_ptr(),
            state_derivatives_len: context.state_derivatives.len(),
            state_derivatives_prev: context.state_derivatives_prev.as_ptr(),
            state_derivatives_prev_len: context.state_derivatives_prev.len(),
            integration_derivative_scale: integration.derivative_scale,
            integration_previous_value_scale: integration.previous_value_scale,
            integration_older_value_scale: integration.older_value_scale,
            integration_previous_derivative_scale: integration.previous_derivative_scale,
            integration_active: u8::from(integration.active),
            limiter_active: &mut context.limiter_active,
            limiting_enabled: u8::from(context.evaluation_mode.limiting_enabled()),
            runtime_status: Default::default(),
            state_candidate_valid: if context.state_candidate_valid.is_empty() {
                std::ptr::null_mut()
            } else {
                context.state_candidate_valid.as_mut_ptr()
            },
            state_candidate_valid_len: context.state_candidate_valid.len(),
            state_older_candidate: if context.state_older_candidate.is_empty() {
                std::ptr::null_mut()
            } else {
                context.state_older_candidate.as_mut_ptr()
            },
            state_older_candidate_len: context.state_older_candidate.len(),
            idtmod_origins: &mut context.idtmod_origins,
            state_integration: context.state_integration_coefficients_ref(),
            gear_derivatives: context
                .own_rule_derivatives()
                .map_or(std::ptr::null(), std::ptr::from_ref),
            evaluation_state_inputs: context.evaluation_state_inputs().as_ptr(),
            evaluation_state_inputs_len: context.evaluation_state_inputs().len(),
            prelude_slots: if context.prelude_slots.is_empty() {
                std::ptr::null_mut()
            } else {
                context.prelude_slots.as_mut_ptr()
            },
            prelude_slots_len: context.prelude_slots.len(),
            analog_effects: context.analog_effects_ptr(),
            analog_occurrences: context.analog_occurrences_ptr(),
            event_deferral: &mut context.event_deferral,
            analog_system: &mut context.analog_system,
            analog_files: &mut context.analog_files,
            simulation_parameters: &context.simulation_parameters,
            static_dae_probe: u8::from(!context.evaluation_mode.dynamic_operators_enabled()),
            small_signal_tape: context
                .small_signal_tape
                .as_deref_mut()
                .map_or(std::ptr::null_mut(), std::ptr::from_mut),
            periodic_frame: context
                .periodic_frame
                .as_deref_mut()
                .map_or(std::ptr::null_mut(), std::ptr::from_mut),
            charge_ledger: if context.charge_ledger.recording() {
                &mut context.charge_ledger
            } else {
                std::ptr::null_mut()
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        Self::unbound()
    }

    /// A context bound to no device: every array null and the status clear.
    /// A compiled SPICE expression reads only the arrays its caller binds.
    pub(crate) fn unbound() -> Self {
        Self {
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

    pub(crate) fn clear_runtime_error(&self) {
        self.runtime_status.clear();
    }

    pub(crate) fn take_runtime_error(&self) -> Option<String> {
        self.take_native_runtime_error().map(|error| error.message)
    }

    pub(crate) fn take_native_runtime_error(&self) -> Option<NativeRuntimeError> {
        self.runtime_status.take()
    }

    pub(crate) fn record_runtime_error(&self, message: impl Into<String>) {
        self.invalidate_task_candidate();
        self.runtime_status
            .record(NativeRuntimeErrorKind::NativeJit, message);
    }

    pub(crate) fn record_invalid_numeric_result(&self, message: impl Into<String>) {
        self.invalidate_task_candidate();
        self.runtime_status
            .record(NativeRuntimeErrorKind::InvalidNumericResult, message);
    }

    fn record_non_finite_contribution(&self, contribution: usize) {
        self.invalidate_task_candidate();
        self.runtime_status.record_contribution(
            NativeRuntimeErrorKind::InvalidNumericResult,
            Some(contribution),
            format!(
                "contribution {contribution} evaluated to a non-finite value (NaN or infinity)"
            ),
        );
    }

    /// Record a refusal the producer has already classified.
    ///
    /// The native helpers call the same `zfilter`, `laplace` and `integer`
    /// code the interpreter does, so they ask it the same question rather than
    /// deciding for themselves — that is what keeps `NativeJit` and
    /// `InvalidNumericResult` lining up with the interpreter's
    /// `InvalidRuntimeOperation` and `InvalidNumericResult` for the same
    /// failure.
    pub(crate) fn record_classified(&self, iterate_dependent: bool, message: impl Into<String>) {
        if iterate_dependent {
            self.record_invalid_numeric_result(message);
        } else {
            self.record_runtime_error(message);
        }
    }

    /// Record a refusal the shared VM helpers already classified for us.
    pub(crate) fn record_vm_error(&self, error: &crate::vm::VmError, message: impl Into<String>) {
        self.record_classified(
            matches!(error, crate::vm::VmError::InvalidNumericResult(_)),
            message,
        );
    }

    fn invalidate_task_candidate(&self) {
        // The journal has the same exclusive dispatch lifetime as task storage.
        if let Some(journal) = unsafe { self.analog_occurrences.as_mut() } {
            journal.invalidate();
        }
        // SAFETY: The dispatch owns the journal slot exclusively, just like its
        // numerical state pointers. Observational dispatches supply null.
        if let Some(slot) = unsafe { self.analog_effects.as_mut() } {
            slot.get_or_insert_with(Default::default)
                .invalidate_candidate(rspice_veriloga_runtime::AnalogEffectError::EvaluationFailed);
        }
    }
}

/// Capture an executed `$finish` call. Machine code evaluates and guards the
/// operand; this helper provides the shared bounded transactional delivery.
///
/// # Safety
/// `ctx` and its non-null journal slot must belong to the exclusive dispatch.
pub unsafe extern "C" fn rspice_finish_native(
    diagnostic: f64,
    ctx: *const EvalContext,
    site: usize,
) -> f64 {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return f64::NAN;
    };
    let Some(slot) = (unsafe { ctx.analog_effects.as_mut() }) else {
        return 0.0;
    };
    let Ok(site) = u32::try_from(site) else {
        ctx.record_runtime_error("analog task site exceeds the supported range");
        return f64::NAN;
    };
    if let Err(error) = slot
        .get_or_insert_with(Default::default)
        .record_finish(site, ctx.time, diagnostic)
    {
        ctx.record_runtime_error(format!("$finish diagnostic level {diagnostic}: {error}"));
        return f64::NAN;
    }
    0.0
}

/// Validate the guard before a task's arguments are evaluated.
///
/// # Safety
/// `ctx` must belong to the exclusive dispatch.
pub unsafe extern "C" fn rspice_task_guard_native(
    guard: f64,
    ctx: *const EvalContext,
    _site: usize,
) -> f64 {
    if guard.is_finite() {
        return guard;
    }
    set_native_context_error_ptr(ctx, "analog task guard is not finite");
    0.0
}

fn set_native_context_error(ctx: &EvalContext, message: impl Into<String>) {
    ctx.record_runtime_error(message);
}

fn set_native_context_error_ptr(ctx: *const EvalContext, message: impl Into<String>) {
    // SAFETY: A non-null pointer comes from the active native entry point.
    if let Some(ctx) = unsafe { ctx.as_ref() } {
        set_native_context_error(ctx, message);
    }
}

/// Pointer form of [`EvalContext::record_classified`].
fn set_native_context_classified_ptr(
    ctx: *const EvalContext,
    iterate_dependent: bool,
    message: impl Into<String>,
) {
    // SAFETY: A non-null pointer comes from the active native entry point.
    if let Some(ctx) = unsafe { ctx.as_ref() } {
        ctx.record_classified(iterate_dependent, message);
    }
}

/// A loop's poll of the run's abort hook, once every
/// [`POLL_INTERVAL`](rspice_veriloga_runtime::loop_abort::POLL_INTERVAL)
/// trips: nonzero, with the stop recorded on the context, when the run has
/// been told to stop, and compiled code then returns early; zero otherwise,
/// and the loop carries on.
#[unsafe(export_name = "rspice_native_loop_poll")]
pub extern "C" fn rspice_native_loop_poll(ctx: *const EvalContext) -> u64 {
    if !rspice_veriloga_runtime::loop_abort::aborted() {
        return 0;
    }
    // SAFETY: A non-null pointer comes from the active native entry point.
    if let Some(ctx) = unsafe { ctx.as_ref() } {
        ctx.invalidate_task_candidate();
        ctx.runtime_status
            .record(NativeRuntimeErrorKind::Aborted, "analog loop stopped");
    }
    1
}

#[unsafe(export_name = "rspice_native_non_finite_contribution_error")]
pub extern "C" fn rspice_native_non_finite_contribution_error(
    ctx: *const EvalContext,
    contribution: usize,
) {
    // SAFETY: A non-null pointer comes from the active native entry point.
    if let Some(ctx) = unsafe { ctx.as_ref() } {
        ctx.record_non_finite_contribution(contribution);
    }
}

#[unsafe(export_name = "rspice_native_limit_state_values_error")]
pub extern "C" fn rspice_native_limit_state_values_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native limit state missing state storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_limit_state_values_bounds_error")]
pub extern "C" fn rspice_native_limit_state_values_bounds_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native limit state index outside state storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_limit_state_initialized_error")]
pub extern "C" fn rspice_native_limit_state_initialized_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native limit state missing initialization flag storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_limit_state_bounds_error")]
pub extern "C" fn rspice_native_limit_state_bounds_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native limit state index outside initialization flag storage; no interpreter fallback",
    );
}

unsafe fn native_limiter_storage(
    ctx: *const EvalContext,
    state_id: usize,
) -> Option<(*mut f64, *mut u8, *mut f64, *mut u8)> {
    if ctx.is_null() {
        rspice_native_limit_state_values_error(ctx);
        return None;
    }
    let ctx = unsafe { &*ctx };
    if ctx.state_values.is_null() {
        set_native_context_error(
            ctx,
            "native limit state missing state storage; no interpreter fallback",
        );
        return None;
    }
    if state_id >= ctx.state_values_len {
        set_native_context_error(
            ctx,
            "native limit state index outside state storage; no interpreter fallback",
        );
        return None;
    }
    if ctx.state_initialized.is_null() {
        set_native_context_error(
            ctx,
            "native limit state missing initialization flag storage; no interpreter fallback",
        );
        return None;
    }
    if state_id >= ctx.state_initialized_len {
        set_native_context_error(
            ctx,
            "native limit state index outside initialization flag storage; no interpreter fallback",
        );
        return None;
    }
    if ctx.state_candidate_valid.is_null()
        || state_id >= ctx.state_candidate_valid_len
        || ctx.state_older_candidate.is_null()
        || state_id >= ctx.state_older_candidate_len
    {
        set_native_context_error(
            ctx,
            "native limit state missing iteration history storage; no interpreter fallback",
        );
        return None;
    }
    Some(unsafe {
        (
            ctx.state_values.add(state_id),
            ctx.state_initialized.add(state_id),
            ctx.state_older_candidate.add(state_id),
            ctx.state_candidate_valid.add(state_id),
        )
    })
}

/// Read the previous Newton value for a named limiter, or use the oriented
/// proposed value before that limiter has produced its first candidate.
///
/// # Safety
/// `ctx` must either be null (which records a native runtime error) or point to
/// a live [`EvalContext`] whose limiter state buffers remain valid for the
/// duration of this call.
#[unsafe(export_name = "rspice_limiter_previous_native")]
pub unsafe extern "C" fn rspice_limiter_previous_native(
    proposed: f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    if ctx.is_null() {
        rspice_native_limit_state_values_error(ctx);
        return 0.0;
    }
    if unsafe { (*ctx).limiting_enabled } == 0 {
        return proposed;
    }

    let Some((state_value, initialized, previous, status)) =
        (unsafe { native_limiter_storage(ctx, state_id) })
    else {
        return 0.0;
    };
    match unsafe { *status } {
        crate::vm::LIMITER_HISTORY_UNINITIALIZED => proposed,
        crate::vm::LIMITER_HISTORY_VALID => unsafe { *previous },
        _ if unsafe { *initialized } == 0 => proposed,
        _ => unsafe { *state_value },
    }
}

/// Publish a named limiter candidate as the previous value for the next
/// Newton evaluation and mark whether it differs from its oriented proposal.
/// Probe and small-signal evaluations return the proposal without reading or
/// mutating limiter state.
///
/// # Safety
/// `ctx` must either be null (which records a native runtime error) or point to
/// a live [`EvalContext`] whose limiter state buffers remain valid for the
/// duration of this call.
#[unsafe(export_name = "rspice_limiter_store_native")]
pub unsafe extern "C" fn rspice_limiter_store_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    if ctx.is_null() {
        rspice_native_limit_state_values_error(ctx);
        return 0.0;
    }
    let context = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            context,
            "native named limiter candidate publish missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let proposed = unsafe { *operands };
    if context.limiting_enabled == 0 {
        return proposed;
    }

    let limiter_active = context.limiter_active;
    if limiter_active.is_null() {
        set_native_context_error(
            context,
            "native named limiter missing convergence storage; no interpreter fallback",
        );
        return 0.0;
    }
    let Some((state_value, initialized, previous, status)) =
        (unsafe { native_limiter_storage(ctx, state_id) })
    else {
        return 0.0;
    };
    let candidate = unsafe { *operands.add(1) };
    if !proposed.is_finite() || !candidate.is_finite() {
        context.record_invalid_numeric_result("$limit proposed value and candidate must be finite");
        return 0.0;
    }
    unsafe {
        crate::vm::pin_limiter_history(
            &mut *status,
            &mut *previous,
            *state_value,
            *initialized != 0,
        );
        *limiter_active |= u8::from(candidate != proposed);
        *state_value = candidate;
        *initialized = 1;
    }
    candidate
}

/// Evaluate and publish the default Newton limiter, preserving probe state.
///
/// # Safety
/// `operands` must address two live values (proposal and step). `ctx` must
/// satisfy the same storage contract as [`rspice_limiter_store_native`].
#[unsafe(export_name = "rspice_default_limit_native")]
pub unsafe extern "C" fn rspice_default_limit_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    if ctx.is_null() || operands.is_null() {
        set_native_context_error_ptr(ctx, "native default limiter missing context or operands");
        return 0.0;
    }
    let context = unsafe { &*ctx };
    let proposed = unsafe { *operands };
    if context.limiting_enabled == 0 {
        return proposed;
    }
    if unsafe { native_limiter_storage(ctx, state_id) }.is_none() {
        return 0.0;
    }
    let previous = unsafe { rspice_limiter_previous_native(proposed, ctx, state_id) };
    let candidate =
        rspice_veriloga_runtime::arithmetic::default_limit_candidate(proposed, previous, unsafe {
            *operands.add(1)
        });
    if !candidate.is_finite() {
        context.record_invalid_numeric_result(
            "$limit requires finite values and a finite nonnegative step",
        );
        return 0.0;
    }
    unsafe { rspice_limiter_store_native([proposed, candidate].as_ptr(), ctx, state_id) }
}

#[unsafe(export_name = "rspice_native_current_probe_error")]
pub extern "C" fn rspice_native_current_probe_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native current probe missing terminal-pair current storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_prior_current_error")]
pub extern "C" fn rspice_native_prior_current_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native prior current load missing contribution current storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_param_given_error")]
pub extern "C" fn rspice_native_param_given_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native param_given load missing parameter-given storage; no interpreter fallback",
    );
}

#[unsafe(export_name = "rspice_native_port_connected_error")]
pub extern "C" fn rspice_native_port_connected_error(ctx: *const EvalContext) {
    set_native_context_error_ptr(
        ctx,
        "native port_connected load missing connection-flag storage; no interpreter fallback",
    );
}

/// External helper function for native x64 table lookup interpolation.
///
/// Argument order is chosen for x64 helper-call codegen: scalar input in XMM0,
/// followed by the dispatch context and table ID in integer argument registers.
///
/// # Safety
/// This function is called from JIT-compiled code with valid pointers.
#[unsafe(export_name = "rspice_table_lookup_native")]
pub unsafe extern "C" fn rspice_table_lookup_native(
    input: f64,
    ctx: *const EvalContext,
    table_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            format!(
                "native table lookup helper missing EvalContext for table {table_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if ctx.lookup_tables.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native table lookup helper missing table storage for table {table_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if table_id >= ctx.lookup_tables_len {
        set_native_context_error(
            ctx,
            format!(
                "native table lookup helper table {table_id} outside table length {}; no interpreter fallback",
                ctx.lookup_tables_len
            ),
        );
        return 0.0;
    }

    let tables = unsafe { std::slice::from_raw_parts(ctx.lookup_tables, ctx.lookup_tables_len) };
    match tables[table_id].evaluate(input) {
        Ok(value) => value,
        Err(refusal) => {
            ctx.record_invalid_numeric_result(refusal.to_string());
            0.0
        }
    }
}

/// Apply a table slope to a payload before final rounding.
///
/// # Safety
/// `operands` must address two f64 values and `ctx` a valid evaluation context.
#[unsafe(export_name = "rspice_table_derivative_apply_native")]
pub unsafe extern "C" fn rspice_table_derivative_apply_native(
    operands: *const f64,
    ctx: *const EvalContext,
    table_id: usize,
) -> f64 {
    unsafe {
        table_apply(
            operands,
            ctx,
            table_id,
            crate::codegen::TableDerivative::First,
        )
    }
}

unsafe fn table_apply(
    operands: *const f64,
    ctx: *const EvalContext,
    table_id: usize,
    order: crate::codegen::TableDerivative,
) -> f64 {
    if ctx.is_null() || operands.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native table derivative action missing operands/context",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if ctx.lookup_tables.is_null() || table_id >= ctx.lookup_tables_len {
        set_native_context_error(
            ctx,
            format!(
                "native table derivative action table {table_id} outside storage length {}",
                ctx.lookup_tables_len
            ),
        );
        return 0.0;
    }
    let table = unsafe { &*ctx.lookup_tables.add(table_id) };
    let result = match table.apply_table_derivative(
        unsafe { *operands },
        unsafe { *operands.add(1) },
        order,
    ) {
        Ok(result) => result,
        Err(refusal) => {
            ctx.record_invalid_numeric_result(refusal.to_string());
            return 0.0;
        }
    };
    if !result.is_finite() {
        ctx.record_invalid_numeric_result("native table derivative action is not representable");
        return 0.0;
    }
    result
}

/// External helper function for idtmod wrapping.
#[unsafe(export_name = "rspice_idtmod_wrap")]
pub extern "C" fn rspice_idtmod_wrap(raw: f64, modulus: f64, offset: f64) -> f64 {
    idtmod_wrapped_value(raw, modulus, offset).unwrap_or(f64::NAN)
}

/// External helper function for limited exponential.
///
/// One line, because the threshold is not this backend's to choose: see
/// [`rspice_veriloga_runtime::rspice_limexp`], which every route shares.
#[unsafe(export_name = "rspice_limexp")]
pub extern "C" fn rspice_limexp(x: f64) -> f64 {
    rspice_veriloga_runtime::rspice_limexp(x)
}

/// External helper function for CMC-style limited exponential.
#[unsafe(export_name = "rspice_limited_exp")]
pub extern "C" fn rspice_limited_exp(x: f64) -> f64 {
    rspice_veriloga_runtime::rspice_limited_exp(x)
}

/// External helper function for exponential.
#[unsafe(export_name = "rspice_exp")]
pub extern "C" fn rspice_exp(x: f64) -> f64 {
    x.va_exp()
}

/// External helper function for natural logarithm.
#[unsafe(export_name = "rspice_log")]
pub extern "C" fn rspice_log(x: f64) -> f64 {
    x.va_ln()
}

/// External helper function for base-10 logarithm.
#[unsafe(export_name = "rspice_log10")]
pub extern "C" fn rspice_log10(x: f64) -> f64 {
    x.va_log10()
}

/// External helper function for sine.
#[unsafe(export_name = "rspice_sin")]
pub extern "C" fn rspice_sin(x: f64) -> f64 {
    x.va_sin()
}

/// External helper function for cosine.
#[unsafe(export_name = "rspice_cos")]
pub extern "C" fn rspice_cos(x: f64) -> f64 {
    x.va_cos()
}

/// External helper function for tangent.
#[unsafe(export_name = "rspice_tan")]
pub extern "C" fn rspice_tan(x: f64) -> f64 {
    x.va_tan()
}

/// External helper function for hyperbolic sine.
#[unsafe(export_name = "rspice_sinh")]
pub extern "C" fn rspice_sinh(x: f64) -> f64 {
    x.va_sinh()
}

/// External helper function for hyperbolic cosine.
#[unsafe(export_name = "rspice_cosh")]
pub extern "C" fn rspice_cosh(x: f64) -> f64 {
    x.va_cosh()
}

/// External helper function for hyperbolic tangent.
#[unsafe(export_name = "rspice_tanh")]
pub extern "C" fn rspice_tanh(x: f64) -> f64 {
    x.va_tanh()
}

/// External helper function for inverse hyperbolic sine.
#[unsafe(export_name = "rspice_asinh")]
pub extern "C" fn rspice_asinh(x: f64) -> f64 {
    x.va_asinh()
}

/// External helper function for inverse hyperbolic cosine.
#[unsafe(export_name = "rspice_acosh")]
pub extern "C" fn rspice_acosh(x: f64) -> f64 {
    x.va_acosh()
}

/// External helper function for inverse hyperbolic tangent.
#[unsafe(export_name = "rspice_atanh")]
pub extern "C" fn rspice_atanh(x: f64) -> f64 {
    x.va_atanh()
}

#[unsafe(export_name = "rspice_expm1")]
pub extern "C" fn rspice_expm1(x: f64) -> f64 {
    x.va_exp_m1()
}

#[unsafe(export_name = "rspice_ln1p")]
pub extern "C" fn rspice_ln1p(x: f64) -> f64 {
    x.va_ln_1p()
}

/// External helper function for arcsine.
#[unsafe(export_name = "rspice_asin")]
pub extern "C" fn rspice_asin(x: f64) -> f64 {
    x.va_asin()
}

/// External helper function for arccosine.
#[unsafe(export_name = "rspice_acos")]
pub extern "C" fn rspice_acos(x: f64) -> f64 {
    x.va_acos()
}

/// External helper function for arctangent.
#[unsafe(export_name = "rspice_atan")]
pub extern "C" fn rspice_atan(x: f64) -> f64 {
    x.va_atan()
}

/// External helper function for floor.
#[unsafe(export_name = "rspice_floor")]
pub extern "C" fn rspice_floor(x: f64) -> f64 {
    x.floor()
}

/// External helper function for ceiling.
#[unsafe(export_name = "rspice_ceil")]
pub extern "C" fn rspice_ceil(x: f64) -> f64 {
    x.ceil()
}

/// External helper function for power.
#[unsafe(export_name = "rspice_pow")]
pub extern "C" fn rspice_pow(base: f64, exponent: f64) -> f64 {
    base.va_powf(exponent)
}

/// External helper function for two-argument arctangent.
#[unsafe(export_name = "rspice_atan2")]
pub extern "C" fn rspice_atan2(y: f64, x: f64) -> f64 {
    y.va_atan2(x)
}

/// External helper function for Euclidean norm.
#[unsafe(export_name = "rspice_hypot")]
pub extern "C" fn rspice_hypot(left: f64, right: f64) -> f64 {
    left.va_hypot(right)
}

/// One-rounding product ratio for derivative expressions.
///
/// # Safety
/// `operands` is null or points to four initialized f64 values. Context and
/// descriptor are unused; this pure helper shares the fixed operand-call ABI.
#[unsafe(export_name = "rspice_product_ratio_native")]
pub unsafe extern "C" fn rspice_product_ratio_native(
    operands: *const f64,
    _ctx: *const EvalContext,
    _descriptor: usize,
) -> f64 {
    if operands.is_null() {
        return f64::NAN;
    }
    let [a, b, c, d] = unsafe { *(operands.cast::<[f64; 4]>()) };
    rspice_veriloga_runtime::arithmetic::product_ratio(a, b, c, d)
}

/// One-rounding sum of products divided by a scalar.
///
/// # Safety
/// `operands` is null or points to `2 * terms + 1` initialized f64 values.
/// The generated caller validates the term count and operand storage.
#[unsafe(export_name = "rspice_sum_products_div_native")]
pub unsafe extern "C" fn rspice_sum_products_div_native(
    operands: *const f64,
    _ctx: *const EvalContext,
    terms: usize,
) -> f64 {
    if operands.is_null() {
        return f64::NAN;
    }
    // Arrays have contiguous, ordered elements and the same alignment as f64.
    let pairs = unsafe { std::slice::from_raw_parts(operands.cast::<[f64; 2]>(), terms) };
    let divisor = unsafe { *operands.add(2 * terms) };
    rspice_veriloga_runtime::arithmetic::sum_products_div(pairs, divisor)
}

/// External helper function for Verilog-A remainder.
#[unsafe(export_name = "rspice_mod")]
pub extern "C" fn rspice_mod(left: f64, right: f64) -> f64 {
    left % right
}

pub(crate) extern "C" fn rspice_remainder_quotient(left: f64, right: f64) -> f64 {
    rspice_veriloga_runtime::arithmetic::remainder_quotient(left, right)
}

pub(crate) extern "C" fn rspice_exp_tail(left: f64, right: f64) -> f64 {
    crate::derivative_rules::exp_tail(left, right)
}

/// Evaluate the shared signed-32-bit Verilog-AMS integer contract for native
/// code. The descriptor selects a cast, a two-operand operation, or one of the
/// bounded constant forms used by the native optimizer.
#[unsafe(export_name = "rspice_integer_operation_native")]
pub unsafe extern "C" fn rspice_integer_operation_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    // `(iterate_dependent, message)`: only a non-finite operand is a property
    // of the point the solver offered, and the shared integer runtime is the
    // only place that knows which it was. A malformed descriptor is the JIT's
    // own fault and never iterate-dependent.
    let result = (|| {
        if operands.is_null() {
            return Err((
                false,
                "native integer operation received null operand storage".to_string(),
            ));
        }
        let kind = descriptor & INTEGER_DESCRIPTOR_KIND_MASK;
        // SAFETY: generated native call sites pass a validated operand run of
        // the length selected by the descriptor kind.
        let left = unsafe { *operands };
        let classify = |error: crate::integer_runtime::IntegerRuntimeError| {
            (error.is_non_finite_operand(), error.to_string())
        };
        if kind == INTEGER_CAST_DESCRIPTOR {
            return real_to_integer(left).map(f64::from).map_err(classify);
        }

        if (INTEGER_BINARY_DESCRIPTOR_BASE..INTEGER_BINARY_DESCRIPTOR_BASE + 11).contains(&kind) {
            let operation = integer_operation_from_code(kind - INTEGER_BINARY_DESCRIPTOR_BASE)
                .ok_or_else(|| {
                    (
                        false,
                        "native integer descriptor has an invalid operation".to_string(),
                    )
                })?;
            // SAFETY: binary descriptors require exactly two operands.
            let right = unsafe { *operands.add(1) };
            return integer_binary(operation, left, right).map_err(classify);
        }

        if (INTEGER_SHIFT_CONST_DESCRIPTOR_BASE..INTEGER_SHIFT_CONST_DESCRIPTOR_BASE + 5)
            .contains(&kind)
        {
            let operation = integer_operation_from_code(kind - INTEGER_SHIFT_CONST_DESCRIPTOR_BASE)
                .ok_or_else(|| {
                    (
                        false,
                        "native integer constant-shift descriptor has an invalid operation"
                            .to_string(),
                    )
                })?;
            let count = ((descriptor >> 8) & 0xff) as f64;
            return integer_binary(operation, left, count).map_err(classify);
        }

        if (INTEGER_BINARY_CONST_DESCRIPTOR_BASE..INTEGER_BINARY_CONST_DESCRIPTOR_BASE + 5)
            .contains(&kind)
        {
            let operation =
                integer_operation_from_code(kind - INTEGER_BINARY_CONST_DESCRIPTOR_BASE)
                    .ok_or_else(|| {
                        (
                            false,
                            "native integer constant descriptor has an invalid operation"
                                .to_string(),
                        )
                    })?;
            let right = ((descriptor >> INTEGER_DESCRIPTOR_PAYLOAD_SHIFT) as u32 as i32) as f64;
            return integer_binary(operation, left, right).map_err(classify);
        }

        Err((
            false,
            "native integer operation received an invalid descriptor".to_string(),
        ))
    })();

    match result {
        Ok(value) => value,
        Err((iterate_dependent, error)) => {
            set_native_context_classified_ptr(
                ctx,
                iterate_dependent,
                format!("Verilog-AMS integer operation failed: {error}"),
            );
            0.0
        }
    }
}

/// External helper function for native x64 Laplace state-space filter
/// evaluation.
///
/// Argument order is chosen to stay within register arguments on both Windows
/// x64 and System V: scalar input in XMM0, then context pointer and filter ID
/// in integer argument registers.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer. The context must own a Laplace filter array whose lifetime covers
/// the call.
#[unsafe(export_name = "rspice_laplace_step_native")]
pub unsafe extern "C" fn rspice_laplace_step_native(
    input: f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native Laplace helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }

    let ctx = unsafe { &*ctx };
    if let Some(output) = unsafe {
        framed_primal(
            ctx,
            crate::vm::PeriodicOperatorKind::Laplace,
            filter_id,
            input,
            None,
            None,
        )
    } {
        return output;
    }
    if ctx.laplace_filters.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native Laplace helper missing filter storage for filter {filter_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if filter_id >= ctx.laplace_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native Laplace helper filter {filter_id} outside filter table length {}; no interpreter fallback",
                ctx.laplace_filters_len
            ),
        );
        return 0.0;
    }

    let filters =
        unsafe { std::slice::from_raw_parts_mut(ctx.laplace_filters, ctx.laplace_filters_len) };
    let coefficients = state_integration_coefficients(ctx);
    let result = if samples_landing(ctx) {
        filters[filter_id].event_sample(input)
    } else if ctx.static_dae_probe != 0 {
        filters[filter_id].static_dae_output(input)
    } else if ctx.analysis_type == 2 && coefficients.active {
        filters[filter_id].step_with_integration(input, coefficients)
    } else if ctx.analysis_type == 2 {
        filters[filter_id].dc_candidate(input)
    } else {
        filters[filter_id].dc_output(input)
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            ctx.record_classified(
                error.is_iterate_dependent(),
                format!("native Laplace filter {filter_id} evaluation failed: {error}"),
            );
            0.0
        }
    }
}

/// Evaluate the exact input derivative of a native Laplace filter without
/// changing either its accepted history or its in-flight candidate.
///
/// Active transient integration uses the current companion-rule input
/// coefficient. Transient operating-point and non-transient analyses use the
/// DC action, matching the reference VM's `LaplaceStateDerivative` contract.
/// Static DAE observations hold internal state and use only the direct action.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer. The context must own a Laplace filter array whose lifetime covers
/// the call, and the calling dispatch must have exclusive access to its
/// runtime status.
#[unsafe(export_name = "rspice_laplace_derivative_native")]
pub unsafe extern "C" fn rspice_laplace_derivative_native(
    input_derivative: f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native Laplace derivative helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }

    let ctx = unsafe { &*ctx };
    if ctx.laplace_filters.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native Laplace derivative helper missing filter storage for filter {filter_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if filter_id >= ctx.laplace_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native Laplace derivative helper filter {filter_id} outside filter table length {}; no interpreter fallback",
                ctx.laplace_filters_len
            ),
        );
        return 0.0;
    }

    if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) }
        && !tape.capturing_readbacks()
    {
        return tape.cut(
            crate::small_signal::Cut::Laplace(filter_id),
            input_derivative,
        );
    }
    let filters = unsafe {
        std::slice::from_raw_parts(ctx.laplace_filters.cast_const(), ctx.laplace_filters_len)
    };
    let filter = &filters[filter_id];
    let coefficients = state_integration_coefficients(ctx);
    // The bool beside each message is the producer's own classification, kept
    // beside the rendered text so the native route lands in the same kind as
    // the interpreter's `LaplaceStateDerivative` arm.
    let result = if ctx.static_dae_probe != 0 || samples_landing(ctx) {
        filter
            .static_dae_input_action(input_derivative)
            .map_err(|error| (error.is_iterate_dependent(), error.to_string()))
    } else if ctx.analysis_type == 2 && coefficients.active {
        match filter.transient_input_gain(coefficients) {
            Ok(gain) => {
                let result = gain * input_derivative;
                if !result.is_finite() || (result == 0.0 && gain != 0.0 && input_derivative != 0.0)
                {
                    // The input derivative is the iterate's.
                    Err((true, "input action is not representable".to_owned()))
                } else {
                    Ok(result)
                }
            }
            Err(error) => Err((error.is_iterate_dependent(), error.to_string())),
        }
    } else {
        filter
            .dc_output(input_derivative)
            .map_err(|error| (error.is_iterate_dependent(), error.to_string()))
    };

    match result {
        Ok(value) => value,
        Err((iterate_dependent, error)) => {
            ctx.record_classified(
                iterate_dependent,
                format!("native Laplace derivative {filter_id} evaluation failed: {error}"),
            );
            0.0
        }
    }
}

/// External helper function for native x64 Z-domain sampled-data filter
/// evaluation.
///
/// Argument order matches `rspice_laplace_step_native`, keeping scalar input
/// in XMM0 and the context pointer/filter ID in integer argument registers.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer. The context must own a zi filter array whose lifetime covers the
/// call.
#[unsafe(export_name = "rspice_zi_step_native")]
pub unsafe extern "C" fn rspice_zi_step_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native zi helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }

    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native zi helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }
    let Some(layout) = crate::codegen::ZiRuntimeLayout::from_native_descriptor(descriptor) else {
        set_native_context_error(
            ctx,
            "native zi helper received an invalid runtime layout descriptor; no interpreter fallback",
        );
        return 0.0;
    };
    let Ok(operand_count) = layout.validate_operand_budget() else {
        set_native_context_error(
            ctx,
            "native zi helper rejected an over-budget runtime layout; no interpreter fallback",
        );
        return 0.0;
    };
    let filter_id = layout.filter_id;
    let operands = unsafe { std::slice::from_raw_parts(operands, operand_count) };
    let input = operands[operands.len() - 2];
    if let Some(output) = unsafe {
        framed_primal(
            ctx,
            crate::vm::PeriodicOperatorKind::Sampled,
            filter_id,
            input,
            None,
            None,
        )
    } {
        return output;
    }
    if ctx.zi_filters.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native zi helper missing filter storage for filter {filter_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if filter_id >= ctx.zi_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native zi helper filter {filter_id} outside filter table length {}; no interpreter fallback",
                ctx.zi_filters_len
            ),
        );
        return 0.0;
    }

    let filters = unsafe { std::slice::from_raw_parts_mut(ctx.zi_filters, ctx.zi_filters_len) };
    if ctx.static_dae_probe != 0 || samples_landing(ctx) {
        return match crate::vm::observe_zi_state(
            &filters[filter_id],
            layout,
            operands,
            ctx.time,
            false,
        ) {
            Ok(value) => value,
            Err(error) => {
                ctx.record_vm_error(
                    &error,
                    format!("native zi filter {filter_id} static observation failed: {error}"),
                );
                0.0
            }
        };
    }
    if !filters[filter_id].definition_is_frozen() {
        match filters[filter_id].frozen_definition(layout, operands) {
            Ok(filter) => filters[filter_id] = filter,
            Err(error) => {
                ctx.record_classified(
                    error.is_iterate_dependent(),
                    format!("native zi filter {filter_id} definition freeze failed: {error}"),
                );
                return 0.0;
            }
        }
    }
    let transition = operands[operands.len() - 1];
    match filters[filter_id].eval_with_transition_constraint(
        input,
        ctx.time,
        ctx.analysis_type == 2,
        transition,
        layout.direct_assignment,
    ) {
        Ok(value) => {
            if ctx.analysis_type == 2 && !ctx.timer_event_bound.is_null() {
                match filters[filter_id].next_event_time(ctx.time) {
                    Ok(event_time) => {
                        let current = unsafe { &mut *ctx.timer_event_bound };
                        *current = current.min(event_time);
                    }
                    Err(error) => {
                        // The interpreter's twin (`Context::transient_event_time`)
                        // makes this unconditionally structural, and it is:
                        // a breakpoint request is scheduling, not evaluation,
                        // so no other iterate answers it differently. Spending
                        // a rejection ladder on it only delays the same
                        // refusal.
                        ctx.record_runtime_error(format!(
                            "native zi filter {filter_id} breakpoint failed: {error}"
                        ));
                        return 0.0;
                    }
                }
            }
            value
        }
        Err(error) => {
            ctx.record_classified(
                error.is_iterate_dependent(),
                format!("native zi filter {filter_id} evaluation failed: {error}"),
            );
            0.0
        }
    }
}

/// External helper for native Z-domain sampled-data filter derivative
/// evaluation.
///
/// # Safety
/// When non-null, `ctx` must point to a live [`EvalContext`] whose
/// `zi_filters` allocation contains `zi_filters_len` initialized entries and
/// remains valid for the call. When non-null, `operands` must point to the
/// contiguous `f64` operand sequence described by `descriptor`. No other code
/// may access the selected Zi filter while this function mutates it.
#[unsafe(export_name = "rspice_zi_derivative_native")]
pub unsafe extern "C" fn rspice_zi_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native zi derivative helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    let Some(layout) = crate::codegen::ZiRuntimeLayout::from_native_descriptor(descriptor) else {
        set_native_context_error(
            ctx,
            "native zi derivative helper received an invalid runtime layout descriptor; no interpreter fallback",
        );
        return 0.0;
    };
    let Ok(operand_count) = layout.validate_operand_budget() else {
        set_native_context_error(
            ctx,
            "native zi derivative helper rejected an over-budget runtime layout; no interpreter fallback",
        );
        return 0.0;
    };
    let filter_id = layout.filter_id;
    // The frame supplies the output, which nothing here moves.
    if ctx.small_signal_tape.is_null()
        && let Some(frame) = unsafe { ctx.periodic_frame.as_ref() }
        && frame
            .site(crate::vm::PeriodicOperatorKind::Sampled, filter_id)
            .is_some()
    {
        return 0.0;
    }
    if operands.is_null() || ctx.zi_filters.is_null() || filter_id >= ctx.zi_filters_len {
        set_native_context_error(
            ctx,
            format!("native zi derivative helper has invalid operands or filter {filter_id}"),
        );
        return 0.0;
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, operand_count) };
    let filters = unsafe { std::slice::from_raw_parts_mut(ctx.zi_filters, ctx.zi_filters_len) };
    if (ctx.static_dae_probe != 0 || samples_landing(ctx)) && ctx.small_signal_tape.is_null() {
        return match crate::vm::observe_zi_state(
            &filters[filter_id],
            layout,
            operands,
            ctx.time,
            true,
        ) {
            Ok(value) => value,
            Err(error) => {
                ctx.record_vm_error(
                    &error,
                    format!("native zi filter {filter_id} static observation failed: {error}"),
                );
                0.0
            }
        };
    }
    if !filters[filter_id].definition_is_frozen() {
        match filters[filter_id].frozen_definition(layout, operands) {
            Ok(filter) => filters[filter_id] = filter,
            Err(error) => {
                ctx.record_classified(
                    error.is_iterate_dependent(),
                    format!("native zi filter {filter_id} definition freeze failed: {error}"),
                );
                return 0.0;
            }
        }
    }
    let derivative = operands[operands.len() - 2];
    let transition = operands[operands.len() - 1];
    if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) }
        && !tape.capturing_readbacks()
    {
        return tape.zi_cut(filter_id, derivative, transition, layout.direct_assignment);
    }
    match filters[filter_id].eval_derivative_with_constraint(
        derivative,
        ctx.time,
        ctx.analysis_type == 2,
        transition,
        layout.direct_assignment,
    ) {
        Ok(value) => value,
        Err(error) => {
            ctx.record_classified(
                error.is_iterate_dependent(),
                format!("native zi filter {filter_id} derivative failed: {error}"),
            );
            0.0
        }
    }
}

/// The tape a small-signal measurement installed on this dispatch, if any:
/// while one is, each operator action records its tangent and returns the
/// tape's seed instead of its own transfer (see [`crate::small_signal`]).
///
/// # Safety
/// The pointer is null or borrowed from the owning `VmContext` for exactly
/// this dispatch, which nothing else touches while it runs.
unsafe fn small_signal_tape<'a>(
    tape: *mut crate::small_signal::SmallSignalTape,
) -> Option<&'a mut crate::small_signal::SmallSignalTape> {
    unsafe { tape.as_mut() }
}

/// A primal of operator site `kind`/`slot` under the context's periodic
/// frame: the frame records `input` (and the initial condition or delay)
/// and supplies the output, touching no operator state, as the interpreter's
/// frame does. `None` without a frame or for a site the frame does not list.
///
/// # Safety
/// The frame pointer is null or borrowed from the owning `VmContext` for
/// exactly this dispatch, which nothing else touches while it runs.
unsafe fn framed_primal(
    ctx: &EvalContext,
    kind: crate::vm::PeriodicOperatorKind,
    slot: usize,
    input: f64,
    initial_condition: Option<f64>,
    delay: Option<f64>,
) -> Option<f64> {
    let frame = unsafe { ctx.periodic_frame.as_mut() }?;
    let site = frame.site(kind, slot)?;
    Some(frame.primal(site, input, initial_condition, delay))
}

fn invalid_native_integration_context(
    ctx: *const EvalContext,
    operator: &str,
    state_id: usize,
    detail: &str,
) -> f64 {
    let message = format!("native {operator} state {state_id} {detail}; no interpreter fallback");
    set_native_context_error_ptr(ctx, message);
    0.0
}

/// The same refusal, for the cases the *value* is responsible for rather than
/// the program: an operand the module's arithmetic on this iterate made
/// non-finite, or a candidate the shared runtime could not evaluate from it.
///
/// The interpreter classifies every one of these as
/// [`VmError::InvalidNumericResult`](crate::vm::VmError::InvalidNumericResult)
/// — `vm::executor`'s `DdtState`, `DdtDerivativeState`, `IdtState` and
/// `IdtDerivativeState` arms — and the native route has to agree, because the
/// two classes mean opposite things to a solve: a rejectable trial sends the
/// DC solve to the next point on its ladder, while a structural refusal ends
/// it at the first stamp. A bias that made a derivative infinite is exactly the
/// case another bias can still converge.
fn nonfinite_native_integration_value(
    ctx: &EvalContext,
    operator: &str,
    state_id: usize,
    detail: &str,
) -> f64 {
    ctx.record_classified(
        true,
        format!("native {operator} state {state_id} {detail}; no interpreter fallback"),
    );
    0.0
}

unsafe fn native_state_storage_is_valid(ctx: &EvalContext, state_id: usize) -> bool {
    state_id < ctx.state_values_len
        && state_id < ctx.state_prev_len
        && state_id < ctx.state_older_len
        && state_id < ctx.state_derivatives_len
        && state_id < ctx.state_derivatives_prev_len
        && state_id < ctx.state_initialized_len
        && state_id < ctx.state_candidate_valid_len
        && state_id < ctx.state_older_candidate_len
        && !ctx.state_values.is_null()
        && !ctx.state_prev.is_null()
        && !ctx.state_older.is_null()
        && !ctx.state_derivatives.is_null()
        && !ctx.state_derivatives_prev.is_null()
        && !ctx.state_initialized.is_null()
        && !ctx.state_candidate_valid.is_null()
        && !ctx.state_older_candidate.is_null()
}

/// Native companion evaluation for `ddt`.
///
/// # Safety
/// `operands` points to one f64 and `ctx` points to a live evaluation context.
#[unsafe(export_name = "rspice_ddt_state_native")]
pub unsafe extern "C" fn rspice_ddt_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    if operands.is_null() || ctx.is_null() {
        return invalid_native_integration_context(
            ctx,
            "ddt",
            state_id,
            "missing operands or context",
        );
    }
    let ctx = unsafe { &*ctx };
    if let Some(output) = unsafe {
        framed_primal(
            ctx,
            crate::vm::PeriodicOperatorKind::Derivative,
            state_id,
            *operands,
            None,
            None,
        )
    } {
        return output;
    }
    if !unsafe { native_state_storage_is_valid(ctx, state_id) } {
        return invalid_native_integration_context(
            ctx,
            "ddt",
            state_id,
            "has invalid state storage",
        );
    }
    let value = unsafe { *operands };
    if samples_landing(ctx)
        && unsafe { *ctx.state_candidate_valid.add(state_id) }
            == crate::vm::INTEGRATION_CANDIDATE_VALID
    {
        return unsafe { *ctx.state_derivatives.add(state_id) };
    }
    if ctx.static_dae_probe != 0
        || (matches!(ctx.analysis_type, 1 | 3) && !ctx.analysis_phase.is_equilibrium())
    {
        if !value.is_finite() {
            return nonfinite_native_integration_value(ctx, "ddt", state_id, "input is not finite");
        }
        return 0.0;
    }
    if ctx.integration_active == 0 && !value.is_finite() {
        // A static solve (the operating point, a DC sweep, a transient's
        // initial point) stamps nothing for a `ddt`, so a charge that is not
        // finite there does not fail the trial; ngspice and Xyce do not load
        // a charge outside transient either. The site keeps no candidate, so
        // no accepted point carries the charge into a transient's history,
        // and the transient's first step meets it again and refuses it.
        let status = unsafe { &mut *ctx.state_candidate_valid.add(state_id) };
        if *status != crate::vm::INTEGRATION_CANDIDATE_NONE {
            *status = crate::vm::INTEGRATION_CANDIDATE_IDLE;
        }
        return 0.0;
    }
    unsafe {
        *ctx.state_candidate_valid.add(state_id) = crate::vm::INTEGRATION_CANDIDATE_FAILED;
    }
    let candidate = match rspice_veriloga_runtime::evaluate_generated_ddt_candidate(
        own_ddt_coefficients(ctx, state_id)
            .copied()
            .unwrap_or_else(|| integration_coefficients(ctx))
            .into(),
        value,
        rspice_veriloga_runtime::GeneratedDdtAcceptedHistory {
            initialized: unsafe { *ctx.state_initialized.add(state_id) != 0 },
            value_previous: unsafe { *ctx.state_prev.add(state_id) },
            value_older: unsafe { *ctx.state_older.add(state_id) },
            derivative_previous: unsafe { *ctx.state_derivatives_prev.add(state_id) },
        },
    ) {
        Ok(candidate) => candidate,
        Err(error) => {
            return nonfinite_native_integration_value(ctx, "ddt", state_id, &error.to_string());
        }
    };
    unsafe {
        *ctx.state_values.add(state_id) = value;
        *ctx.state_derivatives.add(state_id) = candidate.value;
        *ctx.state_older_candidate.add(state_id) = candidate.previous;
        *ctx.state_candidate_valid.add(state_id) = 1;
    }
    candidate.value
}

/// Derivative of a validated DDT candidate at the same state site, along a
/// column the call does not name.
///
/// # Safety
/// `operands` points to two f64 values and `ctx` points to a live context.
#[unsafe(export_name = "rspice_ddt_derivative_native")]
pub unsafe extern "C" fn rspice_ddt_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    unsafe { ddt_derivative_along(operands, ctx, state_id, crate::vm::DerivativeColumn::Value) }
}

/// [`rspice_ddt_derivative_native`] along `column`.
///
/// # Safety
/// As [`rspice_ddt_derivative_native`]; a context's `charge_ledger` is null or
/// borrowed from the owning `VmContext` for exactly this dispatch.
#[inline]
unsafe fn ddt_derivative_along(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
    column: crate::vm::DerivativeColumn,
) -> f64 {
    let operator = "ddt derivative";
    if operands.is_null() || ctx.is_null() {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "missing operands or context",
        );
    }
    let ctx = unsafe { &*ctx };
    if !unsafe { native_state_storage_is_valid(ctx, state_id) } {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "has invalid state storage",
        );
    }
    if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) } {
        let input = unsafe { *operands.add(1) };
        return tape.cut(crate::small_signal::Cut::Derivative(state_id), input);
    }
    // A static solve stamps nothing for a `ddt`, so neither its charge nor
    // the charge's derivative can fail the trial there; see
    // `rspice_ddt_state_native`.
    if ctx.integration_active == 0
        && ctx.static_dae_probe == 0
        && (!matches!(ctx.analysis_type, 1 | 3) || ctx.analysis_phase.is_equilibrium())
    {
        return 0.0;
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, 2) };
    if operands.iter().any(|value| !value.is_finite()) {
        return nonfinite_native_integration_value(
            ctx,
            operator,
            state_id,
            "operands must be finite",
        );
    }
    if ctx.static_dae_probe != 0
        || samples_landing(ctx)
        || (matches!(ctx.analysis_type, 1 | 3) && !ctx.analysis_phase.is_equilibrium())
    {
        return 0.0;
    }
    if unsafe { *ctx.state_candidate_valid.add(state_id) } != 1 {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "requires its current primal candidate",
        );
    }
    if let Some(ledger) = unsafe { ctx.charge_ledger.as_mut() } {
        ledger.record(state_id, column, operands[1]);
    }
    let initialized = unsafe { *ctx.state_initialized.add(state_id) != 0 };
    // The primal candidate has checked the rule's coefficients. With a history
    // the rule's action on a direction is one product; one that is zero or out
    // of the normal range takes the general route below, which gives this same
    // product otherwise.
    let own = own_ddt_coefficients(ctx, state_id);
    let scale = own.map_or(ctx.integration_derivative_scale, |own| own.derivative_scale);
    let action = scale * operands[1];
    if initialized && ctx.integration_active != 0 && action.is_normal() {
        return action;
    }
    match rspice_veriloga_runtime::evaluate_generated_ddt_derivative(
        own.copied()
            .unwrap_or_else(|| integration_coefficients(ctx))
            .into(),
        initialized,
        operands[1],
    ) {
        Ok(value) => value,
        Err(error) => {
            nonfinite_native_integration_value(ctx, operator, state_id, &error.to_string())
        }
    }
}

unsafe fn rspice_integral_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
    wrapped: bool,
) -> f64 {
    let operator = if wrapped { "idtmod" } else { "idt" };
    if operands.is_null() || ctx.is_null() {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "missing operands or context",
        );
    }
    let ctx = unsafe { &*ctx };
    if wrapped {
        // An `idtmod` is supplied its integral and pushes it wrapped, as the
        // interpreter's frame does.
        if let Some(frame) = unsafe { ctx.periodic_frame.as_mut() }
            && let Some(site) =
                frame.site(crate::vm::PeriodicOperatorKind::WrappedIntegral, state_id)
        {
            let operands = unsafe { std::slice::from_raw_parts(operands, 4) };
            let integral = frame.primal(site, operands[0], Some(operands[1]), None);
            return frame
                .wrapped(integral, operands[2], operands[3])
                .unwrap_or_else(|error| {
                    nonfinite_native_integration_value(ctx, operator, state_id, error)
                });
        }
    } else if let Some(output) = unsafe {
        framed_primal(
            ctx,
            crate::vm::PeriodicOperatorKind::Integral,
            state_id,
            *operands,
            Some(*operands.add(1)),
            None,
        )
    } {
        return output;
    }
    if !unsafe { native_state_storage_is_valid(ctx, state_id) } {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "has invalid state storage",
        );
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, if wrapped { 4 } else { 2 }) };
    if samples_landing(ctx)
        && unsafe { *ctx.state_candidate_valid.add(state_id) }
            == crate::vm::INTEGRATION_CANDIDATE_VALID
    {
        let value = unsafe { *ctx.state_values.add(state_id) };
        // As in the VM, keep the outgoing rate on the isolated image.
        unsafe { *ctx.state_derivatives.add(state_id) = operands[0] };
        if !wrapped {
            return value;
        }
        let state = unsafe { ctx.idtmod_origins.as_ref() }.and_then(|m| m.get(&state_id));
        return crate::vm::sample_idtmod(state, value, operands[2], operands[3]).unwrap_or_else(
            |error| {
                ctx.record_vm_error(&error, format!("native idtmod sample {state_id}: {error}"));
                0.0
            },
        );
    }
    let input = operands[0];
    let initial_condition = operands[1];
    use rspice_veriloga_runtime::{
        GeneratedDdtCoefficients, GeneratedIdtAcceptedHistory, evaluate_generated_idt_candidate,
        evaluate_generated_idtmod_candidate,
    };
    let frozen = ctx.static_dae_probe != 0
        || (matches!(ctx.analysis_type, 1 | 3) && !ctx.analysis_phase.is_equilibrium());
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
        unsafe {
            *ctx.state_candidate_valid.add(state_id) = crate::vm::INTEGRATION_CANDIDATE_FAILED;
        }
        (
            state_integration_coefficients(ctx).into(),
            GeneratedIdtAcceptedHistory {
                initialized: unsafe { *ctx.state_initialized.add(state_id) != 0 },
                integral_previous: unsafe { *ctx.state_prev.add(state_id) },
                integral_older: unsafe { *ctx.state_older.add(state_id) },
                input_previous: unsafe { *ctx.state_derivatives_prev.add(state_id) },
            },
        )
    };
    let (value, older_candidate) = if wrapped {
        let mut state = if frozen {
            None
        } else {
            let Some(origins) = (unsafe { ctx.idtmod_origins.as_mut() }) else {
                return invalid_native_integration_context(
                    ctx,
                    operator,
                    state_id,
                    "missing circular-integrator origin storage",
                );
            };
            let state = origins.entry(state_id).or_default();
            state.candidate = None;
            Some(state)
        };
        let origin = state.as_deref().map_or(
            &rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO,
            |state| &state.accepted,
        );
        match evaluate_generated_idtmod_candidate(
            coefficients,
            input,
            initial_condition,
            operands[2],
            operands[3],
            history,
            origin,
        ) {
            Ok(candidate) => {
                if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) } {
                    tape.record_origin(
                        state_id,
                        &candidate.origin,
                        input,
                        candidate.value,
                        operands[2],
                        operands[3],
                    );
                }
                if let Some(state) = state.take() {
                    state.candidate = Some(candidate.origin);
                }
                (candidate.value, candidate.previous)
            }
            Err(error) => {
                return nonfinite_native_integration_value(
                    ctx,
                    operator,
                    state_id,
                    &error.to_string(),
                );
            }
        }
    } else {
        match evaluate_generated_idt_candidate(coefficients, input, initial_condition, history) {
            Ok(candidate) => (
                candidate.value,
                if history.initialized {
                    history.integral_previous
                } else {
                    initial_condition
                },
            ),
            Err(error) => {
                return nonfinite_native_integration_value(
                    ctx,
                    operator,
                    state_id,
                    &error.to_string(),
                );
            }
        }
    };
    if ctx.static_dae_probe != 0 {
        let retained = unsafe {
            if *ctx.state_candidate_valid.add(state_id) == 1 {
                *ctx.state_values.add(state_id)
            } else if *ctx.state_initialized.add(state_id) != 0 {
                *ctx.state_prev.add(state_id)
            } else {
                value
            }
        };
        return if retained.is_finite() {
            retained
        } else {
            nonfinite_native_integration_value(
                ctx,
                operator,
                state_id,
                "has no finite retained static value",
            )
        };
    }
    if frozen {
        return value;
    }
    unsafe {
        *ctx.state_values.add(state_id) = value;
        *ctx.state_derivatives.add(state_id) = input;
        *ctx.state_older_candidate.add(state_id) = older_candidate;
        *ctx.state_candidate_valid.add(state_id) = 1;
    }
    value
}

/// Native companion evaluation for `idt`.
///
/// # Safety
/// `operands` points to two f64 values and `ctx` points to a live context.
#[unsafe(export_name = "rspice_idt_state_native")]
pub unsafe extern "C" fn rspice_idt_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    unsafe { rspice_integral_state_native(operands, ctx, state_id, false) }
}

/// Native companion evaluation for `idtmod`.
///
/// # Safety
/// `operands` points to four f64 values and `ctx` points to a live context.
#[unsafe(export_name = "rspice_idtmod_state_native")]
pub unsafe extern "C" fn rspice_idtmod_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    unsafe { rspice_integral_state_native(operands, ctx, state_id, true) }
}

unsafe fn rspice_integral_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
    wrapped: bool,
) -> f64 {
    use rspice_veriloga_runtime::{
        GeneratedIdtModBranch, evaluate_generated_idt_derivative,
        evaluate_generated_idtmod_derivative,
    };
    let operator = if wrapped {
        "idtmod derivative"
    } else {
        "idt derivative"
    };
    if operands.is_null() || ctx.is_null() {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "missing operands or context",
        );
    }
    let ctx = unsafe { &*ctx };
    if !unsafe { native_state_storage_is_valid(ctx, state_id) } {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "has invalid state storage",
        );
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, if wrapped { 6 } else { 3 }) };
    if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) } {
        // [candidate, input', ic'] or [candidate, modulus, offset, input',
        // ic', modulus'].
        let (input_derivative, modulus, offset, modulus_derivative) = if wrapped {
            (operands[3], operands[1], operands[2], operands[5])
        } else {
            (operands[1], 1.0, 0.0, 0.0)
        };
        let origin = tape.origin(state_id).cloned().or_else(|| {
            unsafe { ctx.idtmod_origins.as_ref() }
                .and_then(|origins| origins.get(&state_id))
                .and_then(|state| state.candidate.clone())
        });
        return match crate::small_signal::circular_modulus_term(
            wrapped,
            origin.as_ref(),
            operands[0],
            modulus,
            offset,
            modulus_derivative,
        ) {
            Ok(term) => {
                tape.integral_cut(
                    state_id,
                    input_derivative,
                    wrapped,
                    operands[0],
                    modulus,
                    offset,
                ) + term
            }
            Err(error) => tape.fail(error),
        };
    }
    if operands.iter().any(|value| !value.is_finite()) {
        return nonfinite_native_integration_value(
            ctx,
            operator,
            state_id,
            "operands must be finite",
        );
    }
    if ctx.static_dae_probe != 0
        || (matches!(ctx.analysis_type, 1 | 3) && !ctx.analysis_phase.is_equilibrium())
    {
        return 0.0;
    }
    if unsafe { *ctx.state_candidate_valid.add(state_id) } != 1 {
        return invalid_native_integration_context(
            ctx,
            operator,
            state_id,
            "requires its current primal candidate",
        );
    }
    let initialized = unsafe { *ctx.state_initialized.add(state_id) != 0 };
    let coefficients = state_integration_coefficients(ctx).into();
    if samples_landing(ctx) {
        if !wrapped {
            return 0.0;
        }
        let origin = unsafe { ctx.idtmod_origins.as_ref() }
            .and_then(|m| m.get(&state_id))
            .and_then(|state| state.candidate.as_ref());
        return crate::small_signal::circular_modulus_term(
            true,
            origin,
            unsafe { *ctx.state_values.add(state_id) },
            operands[1],
            operands[2],
            operands[5],
        )
        .unwrap_or_else(|error| {
            ctx.record_vm_error(
                &error,
                format!("native idtmod sample derivative {state_id}: {error}"),
            );
            0.0
        });
    }
    let result = if wrapped {
        let Some(origin) = (unsafe { ctx.idtmod_origins.as_ref() })
            .and_then(|origins| origins.get(&state_id))
            .and_then(|state| state.candidate.as_ref())
        else {
            return invalid_native_integration_context(
                ctx,
                operator,
                state_id,
                "missing candidate origin",
            );
        };
        evaluate_generated_idtmod_derivative(
            coefficients,
            initialized,
            [operands[3], operands[4], operands[5]],
            GeneratedIdtModBranch {
                origin,
                value: operands[0],
                modulus: operands[1],
                offset: operands[2],
            },
        )
        .map_err(|error| error.to_string())
    } else {
        evaluate_generated_idt_derivative(coefficients, initialized, [operands[1], operands[2]])
            .map_err(|error| error.to_string())
    };
    match result {
        Ok(value) => value,
        Err(error) => nonfinite_native_integration_value(ctx, operator, state_id, &error),
    }
}

/// Evaluate an initialized or initial-condition integral derivative.
///
/// # Safety
/// `operands` contains three f64 values; `ctx` owns the live state buffers.
#[unsafe(export_name = "rspice_idt_derivative_state_native")]
pub unsafe extern "C" fn rspice_idt_derivative_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    unsafe { rspice_integral_derivative_native(operands, ctx, state_id, false) }
}

/// Evaluate a derivative on the current circular-integrator branch.
///
/// # Safety
/// `operands` contains six f64 values; `ctx` owns the live state buffers.
#[unsafe(export_name = "rspice_idtmod_derivative_state_native")]
pub unsafe extern "C" fn rspice_idtmod_derivative_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    state_id: usize,
) -> f64 {
    unsafe { rspice_integral_derivative_native(operands, ctx, state_id, true) }
}

/// Native companion Jacobian evaluation for `idt` and `idtmod`.
///
/// # Safety
/// `operands` points to one f64 and `ctx` points to a live context.
#[unsafe(export_name = "rspice_idt_jacobian_native")]
pub unsafe extern "C" fn rspice_idt_jacobian_native(
    operands: *const f64,
    ctx: *const EvalContext,
    _state_id: usize,
) -> f64 {
    if operands.is_null() || ctx.is_null() {
        return invalid_native_integration_context(
            ctx,
            "idt Jacobian",
            0,
            "missing operands or context",
        );
    }
    let ctx = unsafe { &*ctx };
    if let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) } {
        return tape.cut(crate::small_signal::Cut::Integral(None), unsafe {
            *operands
        });
    }
    let coefficients = state_integration_coefficients(ctx);
    if ctx.static_dae_probe == 0
        && coefficients.active
        && (!matches!(ctx.analysis_type, 1 | 3) || ctx.analysis_phase.is_equilibrium())
    {
        (unsafe { *operands }) / coefficients.derivative_scale
    } else {
        0.0
    }
}

/// External helper function for native x64 one-shot and periodic timer events.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer. Invalid pointers are reported through the native runtime error
/// channel; native mode never dispatches the bytecode interpreter for recovery.
#[unsafe(export_name = "rspice_timer_state_native")]
pub unsafe extern "C" fn rspice_timer_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    timer_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native timer helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native timer helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 4) };
    if ctx.analysis_type != 2 {
        if !matches!(ctx.analysis_type, 0 | 1 | 3 | 4) {
            set_native_context_error(
                ctx,
                format!(
                    "native timer helper received invalid analysis type {}",
                    ctx.analysis_type
                ),
            );
        }
        return 0.0;
    }
    if ctx.static_dae_probe != 0 {
        return 0.0;
    }
    let (result, next_event) = match crate::vm::timer_site_evaluation(
        [operands[0], operands[1], operands[2], operands[3]],
        timer_id,
        // Both fields are distinct and exclusively owned by this dispatch.
        unsafe {
            ctx.timer_firings
                .as_mut()
                .map(|timers| (timers, ctx.event_deferral.as_ref().copied().unwrap_or(0)))
        },
        ctx.time,
        ctx.timestep,
        ctx.timer_accepted_time,
    ) {
        Ok(result) => result,
        Err(error) => {
            ctx.record_vm_error(&error, error.to_string());
            return 0.0;
        }
    };
    if let Some(next_event) = next_event
        && !ctx.timer_event_bound.is_null()
    {
        let bound = unsafe { &mut *ctx.timer_event_bound };
        *bound = bound.min(next_event);
    }
    // The dispatch holds exclusive access to both distinct context fields.
    if let (Some(firings), Some(deferral)) =
        unsafe { (ctx.timer_firings.as_mut(), ctx.event_deferral.as_mut()) }
    {
        firings
            .gate(deferral, timer_id, result)
            .unwrap_or_else(|error| {
                set_native_context_error(ctx, error.to_string());
                0.0
            })
    } else {
        gate_native_event(ctx, result)
    }
}

/// External helper function for native x64 transition filters.
///
/// `operands` points to four contiguous f64 values emitted by the JIT in VM
/// stack order: input, delay, rise time, and fall time. Passing a pointer keeps
/// the x64 ABI simple on Windows, where four scalar arguments would force the
/// context and filter id onto the stack.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer and a valid four-element operand slice. Invalid pointers are
/// reported through the native runtime error channel; native mode never
/// dispatches the bytecode interpreter for recovery.
#[unsafe(export_name = "rspice_transition_state_native")]
pub unsafe extern "C" fn rspice_transition_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native transition helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native transition helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 4) };
    let input = operands[0];
    let delay = operands[1];
    let rise_time = operands[2];
    let fall_time = operands[3];
    if let Err(error) =
        crate::vm::TransitionFilter::validate_operands(input, ctx.time, delay, rise_time, fall_time)
    {
        set_native_context_error(ctx, format!("native transition: {error}"));
        return 0.0;
    }
    if matches!(ctx.analysis_type, 1 | 3) && ctx.static_dae_probe == 0 {
        return input;
    }
    if !matches!(ctx.analysis_type, 0..=4) {
        set_native_context_error(
            ctx,
            format!(
                "native transition helper received invalid analysis type {}",
                ctx.analysis_type
            ),
        );
        return 0.0;
    }

    if ctx.transition_filters.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native transition helper missing filter storage for filter {filter_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if filter_id >= ctx.transition_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native transition helper filter {filter_id} outside filter table length {}; no interpreter fallback",
                ctx.transition_filters_len
            ),
        );
        return 0.0;
    }

    let filters = unsafe {
        std::slice::from_raw_parts_mut(ctx.transition_filters, ctx.transition_filters_len)
    };
    let result = if samples_landing(ctx) {
        filters[filter_id]
            .event_sample(input, ctx.time, delay, rise_time, fall_time)
            .map(|evaluation| evaluation.output)
    } else if ctx.static_dae_probe != 0 {
        filters[filter_id]
            .static_dae_with_input_coefficient(input, ctx.time, delay, rise_time, fall_time)
            .map(|evaluation| evaluation.output)
    } else if ctx.analysis_type == 2 {
        filters[filter_id].eval(input, ctx.time, delay, rise_time, fall_time)
    } else {
        filters[filter_id].eval_operating_point(input, ctx.time, delay, rise_time, fall_time)
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            set_native_context_error(ctx, format!("native transition: {error}"));
            0.0
        }
    }
}

/// Read-only exact local derivative of a native transition candidate.
///
/// `operands` contains input, input derivative, delay, rise time, and fall
/// time. Transient mode recomputes the candidate branch from accepted state;
/// operating-point and small-signal modes return the unity action required by
/// the LRM without touching transition history.
///
/// # Safety
/// Called from verified JIT code with a valid context and five operands.
#[unsafe(export_name = "rspice_transition_derivative_native")]
pub unsafe extern "C" fn rspice_transition_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native transition derivative helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native transition derivative helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, 5) };
    if unsafe { small_signal_tape(ctx.small_signal_tape) }.is_some() {
        // `transition` passes a small signal through unchanged.
        return operands[1];
    }
    if !matches!(ctx.analysis_type, 0..=4) {
        set_native_context_error(
            ctx,
            format!(
                "native transition derivative helper received invalid analysis type {}",
                ctx.analysis_type
            ),
        );
        return 0.0;
    }

    if ctx.analysis_type != 2 && ctx.static_dae_probe == 0 {
        match crate::vm::TransitionFilter::validate_operands(
            operands[0],
            ctx.time,
            operands[2],
            operands[3],
            operands[4],
        ) {
            Ok(()) if operands[1].is_finite() => return operands[1],
            Ok(()) => {
                set_native_context_error(
                    ctx,
                    format!(
                        "native transition derivative: input derivative must be finite, got {}",
                        operands[1]
                    ),
                );
                return 0.0;
            }
            Err(error) => {
                set_native_context_error(ctx, format!("native transition derivative: {error}"));
                return 0.0;
            }
        }
    }

    if ctx.transition_filters.is_null() || filter_id >= ctx.transition_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native transition derivative helper filter {filter_id} outside available filter storage; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    let filters =
        unsafe { std::slice::from_raw_parts(ctx.transition_filters, ctx.transition_filters_len) };
    let result = if samples_landing(ctx) {
        filters[filter_id].event_sample_derivative(
            operands[0],
            operands[1],
            ctx.time,
            operands[2],
            operands[3],
            operands[4],
        )
    } else if ctx.static_dae_probe != 0 {
        filters[filter_id].static_dae_derivative(
            operands[0],
            operands[1],
            ctx.time,
            operands[2],
            operands[3],
            operands[4],
        )
    } else {
        filters[filter_id].eval_derivative(
            operands[0],
            operands[1],
            ctx.time,
            operands[2],
            operands[3],
            operands[4],
            ctx.analysis_type,
        )
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            set_native_context_error(ctx, format!("native transition derivative: {error}"));
            0.0
        }
    }
}

/// External helper function for native x64 slew-rate filters.
///
/// `operands` points to three contiguous f64 values emitted by the JIT in VM
/// stack order: input, max positive slew, and max negative slew. Passing a
/// pointer keeps helper-call ABI handling identical to `transition(...)`.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer and a valid three-element operand slice. Invalid pointers are
/// reported through the native runtime error channel; native mode never
/// dispatches the bytecode interpreter for recovery.
#[unsafe(export_name = "rspice_slew_state_native")]
pub unsafe extern "C" fn rspice_slew_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native slew helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native slew helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 3) };
    let input = operands[0];
    let max_pos_slew = operands[1];
    let max_neg_slew = operands[2];
    let NormalizedSlewRates::Limited(rates) =
        (match normalize_slew_rates(Some(max_pos_slew), Some(max_neg_slew)) {
            Ok(rates) => rates,
            Err(error) => {
                ctx.record_invalid_numeric_result(format!("slew: {error}"));
                return 0.0;
            }
        })
    else {
        set_native_context_error(ctx, "stateful slew helper encoded passthrough rates");
        return 0.0;
    };

    if ctx.slew_filters.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native slew helper missing filter storage for filter {filter_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if filter_id >= ctx.slew_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native slew helper filter {filter_id} outside filter table length {}; no interpreter fallback",
                ctx.slew_filters_len
            ),
        );
        return 0.0;
    }

    let filters = unsafe { std::slice::from_raw_parts_mut(ctx.slew_filters, ctx.slew_filters_len) };
    if samples_landing(ctx)
        && let Some(output) = filters[filter_id].event_sample(ctx.time)
    {
        return output;
    }
    if ctx.static_dae_probe != 0 && matches!(ctx.analysis_type, 0..=4) {
        return match filters[filter_id].static_dae_with_input_coefficient(input, ctx.time) {
            Ok(evaluation) => evaluation.output,
            Err(error) => {
                set_native_context_error(ctx, error);
                0.0
            }
        };
    }
    match ctx.analysis_type {
        2 => filters[filter_id].eval(input, ctx.time, rates),
        0 | 4 => filters[filter_id].eval_operating_point(input, ctx.time),
        // Small-signal analyses observe a unity transfer from the first
        // argument and never mutate accepted or candidate slew state.
        1 | 3 => input,
        _ => {
            set_native_context_error(
                ctx,
                format!(
                    "native slew helper received invalid analysis type {}",
                    ctx.analysis_type
                ),
            );
            0.0
        }
    }
}

/// Read-only exact local derivative of a native slew candidate.
///
/// # Safety
/// Called from verified JIT code with a valid context and six operands in
/// source/Jacobian order.
#[unsafe(export_name = "rspice_slew_derivative_native")]
pub unsafe extern "C" fn rspice_slew_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    filter_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native slew derivative helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native slew derivative helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }
    let operands = unsafe { std::slice::from_raw_parts(operands, 6) };
    let NormalizedSlewRates::Limited(rates) =
        (match normalize_slew_rates(Some(operands[2]), Some(operands[4])) {
            Ok(rates) => rates,
            Err(error) => {
                ctx.record_invalid_numeric_result(format!("slew derivative: {error}"));
                return 0.0;
            }
        })
    else {
        set_native_context_error(
            ctx,
            "stateful slew derivative helper encoded passthrough rates",
        );
        return 0.0;
    };
    if ctx.slew_filters.is_null() || filter_id >= ctx.slew_filters_len {
        set_native_context_error(
            ctx,
            format!(
                "native slew derivative helper filter {filter_id} outside available filter storage; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if unsafe { small_signal_tape(ctx.small_signal_tape) }.is_some() {
        let filters = unsafe { std::slice::from_raw_parts(ctx.slew_filters, ctx.slew_filters_len) };
        return filters[filter_id].small_signal_input_gain() * operands[1];
    }
    if samples_landing(ctx) {
        let filter = unsafe { &*ctx.slew_filters.add(filter_id) };
        if filter.event_sample(ctx.time).is_some() {
            return 0.0;
        }
    }
    if ctx.static_dae_probe != 0 && matches!(ctx.analysis_type, 0..=4) {
        let filters = unsafe { std::slice::from_raw_parts(ctx.slew_filters, ctx.slew_filters_len) };
        return match filters[filter_id].static_dae_derivative(
            operands[0],
            operands[1],
            operands[3],
            operands[5],
            ctx.time,
        ) {
            Ok(value) => value,
            Err(error) => {
                set_native_context_error(ctx, error);
                0.0
            }
        };
    }
    match ctx.analysis_type {
        2 => {
            let filters =
                unsafe { std::slice::from_raw_parts(ctx.slew_filters, ctx.slew_filters_len) };
            filters[filter_id].eval_derivative(
                operands[0],
                operands[1],
                operands[3],
                operands[5],
                ctx.time,
                rates,
            )
        }
        0 | 1 | 3 | 4 => operands[1],
        analysis_type => {
            set_native_context_error(
                ctx,
                format!(
                    "native slew derivative helper received invalid analysis type {analysis_type}"
                ),
            );
            0.0
        }
    }
}

/// External helper function for native x64 absolute-delay buffers.
///
/// `operands` points to two contiguous f64 values emitted by the JIT in VM
/// stack order: input and delay time. Native mode requires preallocated delay
/// buffer storage in transient analysis and hard-fails rather than dispatching
/// the bytecode interpreter when storage is missing.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer and a valid two-element operand slice. Invalid pointers are reported
/// through the native runtime error channel.
#[unsafe(export_name = "rspice_absdelay_state_native")]
pub unsafe extern "C" fn rspice_absdelay_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, false, 0) }
}

#[unsafe(export_name = "rspice_absdelay_state_max_native")]
pub unsafe extern "C" fn rspice_absdelay_state_max_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, true, 0) }
}

#[unsafe(export_name = "rspice_absdelay_derivative_native")]
pub unsafe extern "C" fn rspice_absdelay_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, false, 1) }
}

#[unsafe(export_name = "rspice_absdelay_derivative_max_native")]
pub unsafe extern "C" fn rspice_absdelay_derivative_max_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, true, 1) }
}

/// Apply the input/timing mixed partial of an absolute-delay candidate.
///
/// # Safety
/// `operands` must address four f64 values and `ctx` a valid evaluation context,
/// as for the first-derivative helper.
#[unsafe(export_name = "rspice_absdelay_mixed_derivative_native")]
pub unsafe extern "C" fn rspice_absdelay_mixed_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, false, 2) }
}

/// Apply the mixed partial with an explicit maximum-delay operand.
///
/// # Safety
/// `operands` must address five f64 values and `ctx` a valid evaluation context.
#[unsafe(export_name = "rspice_absdelay_mixed_derivative_max_native")]
pub unsafe extern "C" fn rspice_absdelay_mixed_derivative_max_native(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
) -> f64 {
    unsafe { rspice_absdelay_native_impl(operands, ctx, buffer_id, true, 2) }
}

unsafe fn rspice_absdelay_native_impl(
    operands: *const f64,
    ctx: *const EvalContext,
    buffer_id: usize,
    has_max_delay: bool,
    action: u8,
) -> f64 {
    let derivative = action != 0;
    let mixed = action == 2;
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native absdelay helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native absdelay helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operand_count = match (has_max_delay, derivative) {
        (false, false) => 2,
        (true, false) => 3,
        (false, true) => 4,
        (true, true) => 5,
    };
    let operands = unsafe { std::slice::from_raw_parts(operands, operand_count) };
    let input = operands[0];
    let (input_derivative, delay_time, delay_derivative, max_delay) = if derivative {
        (
            operands[1],
            operands[2],
            operands[3],
            if has_max_delay {
                Some(operands[4])
            } else {
                None
            },
        )
    } else {
        (
            0.0,
            operands[1],
            0.0,
            if has_max_delay {
                Some(operands[2])
            } else {
                None
            },
        )
    };
    if !derivative
        && let Some(output) = unsafe {
            framed_primal(
                ctx,
                crate::vm::PeriodicOperatorKind::Delay,
                buffer_id,
                input,
                None,
                Some(delay_time),
            )
        }
    {
        return output;
    }
    use rspice_veriloga_runtime::transport_delay::DelayAction;
    let action = DelayAction::from_direction(
        derivative.then_some([input_derivative, delay_derivative]),
        mixed,
    );
    if ctx.delay_buffers.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native absdelay helper missing delay-buffer storage for buffer {buffer_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if buffer_id >= ctx.delay_buffers_len {
        set_native_context_error(
            ctx,
            format!(
                "native absdelay helper buffer {buffer_id} outside delay-buffer table length {}; no interpreter fallback",
                ctx.delay_buffers_len
            ),
        );
        return 0.0;
    }

    let buffers =
        unsafe { std::slice::from_raw_parts_mut(ctx.delay_buffers, ctx.delay_buffers_len) };
    if derivative && let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) } {
        // VAMS 2023 4.5.7 holds the delay constant in small-signal analyses,
        // so neither its partial nor the mixed action carries a tangent.
        return match buffers[buffer_id].small_signal_delay(ctx.time, input, delay_time, max_delay) {
            Err(error) => tape.fail(crate::vm::VmError::InvalidNumericResult(format!(
                "absdelay: {error}"
            ))),
            Ok(_) if mixed => 0.0,
            Ok(delay) => tape.cut(
                crate::small_signal::Cut::Delay {
                    buffer: buffer_id,
                    delay,
                },
                input_derivative,
            ),
        };
    }
    if ctx.static_dae_probe != 0 {
        return match buffers[buffer_id].static_dae(ctx.time, input, delay_time, max_delay, action) {
            Ok(value) => value,
            Err(error) => {
                set_native_context_error(ctx, error);
                0.0
            }
        };
    }
    if ctx.analysis_type != 2 {
        if !matches!(ctx.analysis_type, 0 | 1 | 3 | 4) {
            set_native_context_error(
                ctx,
                format!(
                    "native absdelay helper received invalid analysis type {}",
                    ctx.analysis_type
                ),
            );
            return 0.0;
        }
        let result = if derivative {
            buffers[buffer_id]
                .small_signal_delay(ctx.time, input, delay_time, max_delay)
                .map(|_| if mixed { 0.0 } else { input_derivative })
        } else {
            buffers[buffer_id].eval_operating_point(ctx.time, input, delay_time, max_delay)
        };
        return match result {
            Ok(value) => value,
            Err(error) => {
                set_native_context_error(ctx, error);
                0.0
            }
        };
    }
    match buffers[buffer_id].eval_before_arrival(ctx.time, input, delay_time, max_delay, action) {
        Ok(value) => value,
        Err(error) => {
            set_native_context_error(ctx, error);
            0.0
        }
    }
}

/// External helper function for native x64 threshold-crossing detectors.
///
/// `operands` points to five contiguous f64 values emitted by the JIT in VM
/// stack order: expression, direction, time tolerance, expression tolerance,
/// and enable. Native mode requires
/// preallocated detector storage and hard-fails through the native runtime
/// error channel when it is missing.
///
/// # Safety
/// This function is called from JIT-compiled code with a valid EvalContext
/// pointer and a valid five-element operand slice. Invalid pointers are reported
/// through the native runtime error channel.
#[unsafe(export_name = "rspice_cross_state_native")]
pub unsafe extern "C" fn rspice_cross_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    detector_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native cross helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native cross helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 5) };
    let value = operands[0];
    let direction_raw = operands[1];
    let time_tol = operands[2];
    let expr_tol = operands[3];
    let direction = match event_integer_operand("cross direction", direction_raw) {
        Ok(direction) => direction,
        Err((iterate_dependent, error)) => {
            ctx.record_classified(iterate_dependent, error);
            return 0.0;
        }
    };
    let enabled = match event_integer_operand("cross enable", operands[4]) {
        Ok(enable) => enable != 0,
        Err((iterate_dependent, error)) => {
            ctx.record_classified(iterate_dependent, error);
            return 0.0;
        }
    };
    if ctx.cross_detectors.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native cross helper missing detector storage for detector {detector_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if detector_id >= ctx.cross_detectors_len {
        set_native_context_error(
            ctx,
            format!(
                "native cross helper detector {detector_id} outside detector table length {}; no interpreter fallback",
                ctx.cross_detectors_len
            ),
        );
        return 0.0;
    }

    let detectors =
        unsafe { std::slice::from_raw_parts_mut(ctx.cross_detectors, ctx.cross_detectors_len) };
    let evaluation = if ctx.static_dae_probe != 0 {
        crate::vm::CrossDetector::observe_event(value, ctx.time, time_tol, expr_tol)
    } else {
        detectors[detector_id].eval_event(value, ctx.time, direction, time_tol, expr_tol, enabled)
    };
    let crossed = match evaluation {
        Ok(crossed) => crossed,
        Err(error) => {
            set_native_context_error(ctx, format!("cross evaluation failed: {error}"));
            return 0.0;
        }
    };
    if ctx.analysis_type == 2 {
        gate_native_event(ctx, crossed)
    } else {
        0.0
    }
}

/// External helper function for native x64 `above(...)` event detectors.
///
/// `operands` contains expression, time tolerance, expression tolerance, and
/// enable. Detector storage is shared with `cross(...)`, with a distinct slot
/// allocated for every expression.
///
/// # Safety
/// Called from JIT code with a valid four-element operand slice and evaluation
/// context. Invalid pointers and state slots are reported through the native
/// runtime error channel.
#[unsafe(export_name = "rspice_above_state_native")]
pub unsafe extern "C" fn rspice_above_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    detector_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native above helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native above helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 4) };
    if !operands[3].is_finite() {
        ctx.record_classified(true, "above enable must be finite");
        return 0.0;
    }
    let enabled = operands[3] != 0.0;
    if ctx.cross_detectors.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native above helper missing detector storage for detector {detector_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if detector_id >= ctx.cross_detectors_len {
        set_native_context_error(
            ctx,
            format!(
                "native above helper detector {detector_id} outside detector table length {}; no interpreter fallback",
                ctx.cross_detectors_len
            ),
        );
        return 0.0;
    }

    let detectors =
        unsafe { std::slice::from_raw_parts_mut(ctx.cross_detectors, ctx.cross_detectors_len) };
    let result = if ctx.static_dae_probe != 0 {
        crate::vm::CrossDetector::observe_event(operands[0], ctx.time, operands[1], operands[2])
    } else if rspice_veriloga_runtime::analysis_query_mask(
        ctx.analysis_type,
        ctx.analysis_phase,
        false,
        false,
    ) & (1 << 5)
        != 0
    {
        detectors[detector_id].eval_above_static(
            operands[0],
            ctx.time,
            operands[1],
            operands[2],
            enabled,
        )
    } else {
        detectors[detector_id].eval_above(operands[0], ctx.time, operands[1], operands[2], enabled)
    };
    match result {
        Ok(result) => gate_native_event(ctx, result),
        Err(error) => {
            set_native_context_error(ctx, format!("above evaluation failed: {error}"));
            0.0
        }
    }
}

/// The same per-evaluation flags as the VM, borrowed only during this call.
#[inline]
fn samples_landing(ctx: &EvalContext) -> bool {
    // SAFETY: the dispatcher lends this evaluation's deferral byte, or
    // leaves the pointer null on paths that cannot deliver events.
    unsafe { ctx.event_deferral.as_ref() }.is_some_and(|flags| flags & crate::vm::EVENT_SAMPLE != 0)
}

/// Defer an event a native helper fired when the evaluation defers events
/// ([`crate::vm::VmContext::gate_analog_event`]).
#[inline]
fn gate_native_event(ctx: &EvalContext, fired: f64) -> f64 {
    if ctx.event_deferral.is_null() {
        return fired;
    }
    // SAFETY: the pointer is the evaluating context's own deferral byte,
    // exclusive for the evaluation like every other mutable lane it carries.
    crate::vm::gate_analog_event(unsafe { &mut *ctx.event_deferral }, fired)
}

/// External helper for native x64 `last_crossing(...)` history.
///
/// # Safety
/// Called from JIT code with a valid two-element operand slice containing the
/// expression value and direction, plus a valid evaluation context.
#[unsafe(export_name = "rspice_last_crossing_state_native")]
pub unsafe extern "C" fn rspice_last_crossing_state_native(
    operands: *const f64,
    ctx: *const EvalContext,
    detector_id: usize,
) -> f64 {
    if ctx.is_null() {
        set_native_context_error_ptr(
            ctx,
            "native last_crossing helper missing EvalContext; no interpreter fallback",
        );
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    if operands.is_null() {
        set_native_context_error(
            ctx,
            "native last_crossing helper missing operands; no interpreter fallback",
        );
        return 0.0;
    }

    let operands = unsafe { std::slice::from_raw_parts(operands, 2) };
    let direction = match event_integer_operand("last_crossing direction", operands[1]) {
        Ok(direction) => direction,
        Err((iterate_dependent, error)) => {
            ctx.record_classified(iterate_dependent, error);
            return -1.0;
        }
    };
    if ctx.cross_detectors.is_null() {
        set_native_context_error(
            ctx,
            format!(
                "native last_crossing helper missing detector storage for detector {detector_id}; no interpreter fallback"
            ),
        );
        return 0.0;
    }
    if detector_id >= ctx.cross_detectors_len {
        set_native_context_error(
            ctx,
            format!(
                "native last_crossing helper detector {detector_id} outside detector table length {}; no interpreter fallback",
                ctx.cross_detectors_len
            ),
        );
        return 0.0;
    }

    let detectors =
        unsafe { std::slice::from_raw_parts_mut(ctx.cross_detectors, ctx.cross_detectors_len) };
    let crossing_time =
        match detectors[detector_id].eval_last_crossing(operands[0], ctx.time, direction) {
            Ok(crossing_time) => crossing_time,
            Err(error) => {
                set_native_context_error(ctx, format!("last_crossing evaluation failed: {error}"));
                return -1.0;
            }
        };
    if ctx.analysis_type == 2 || ctx.static_dae_probe != 0 {
        crossing_time
    } else {
        -1.0
    }
}

/// Resolve a native x64 runtime-indexed variable slot.
///
/// This resolver is deliberately side-effect free. A null return means the
/// generated caller must publish a dispatch-local diagnostic before returning.
///
/// # Safety
/// A non-null `base_ptr` must point to at least `len` contiguous `f64` values.
#[unsafe(export_name = "rspice_dynamic_variable_slot_native")]
pub unsafe extern "C" fn rspice_dynamic_variable_slot_native(
    raw_index: f64,
    base_ptr: *mut f64,
    len: usize,
    lower: i64,
) -> *mut f64 {
    if base_ptr.is_null() || len == 0 {
        return std::ptr::null_mut();
    }
    let Ok(len_i64) = i64::try_from(len) else {
        return std::ptr::null_mut();
    };

    let Some(offset) = dynamic_variable_offset(raw_index, len_i64, lower) else {
        return std::ptr::null_mut();
    };

    unsafe { base_ptr.add(offset) }
}

/// Publish a runtime-indexed variable failure to the active dispatch.
///
/// The argument layout matches the slot resolver except that the first integer
/// argument is the dispatch context rather than the variable base pointer.
#[unsafe(export_name = "rspice_native_dynamic_variable_error")]
pub extern "C" fn rspice_native_dynamic_variable_error(
    raw_index: f64,
    ctx: *const EvalContext,
    len: usize,
    lower: i64,
) -> f64 {
    // A non-finite index is the one failure here that belongs to the point the
    // solver offered: the index expression is the module's arithmetic on the
    // iterate, and `ArrayIndexError::NonFinite` is exactly what the
    // interpreter classifies as rejectable. A rounded-out-of-range index, an
    // index outside the declared bounds, zero-length storage and a length the
    // native bounds range cannot hold are all structural on both routes.
    let mut iterate_dependent = false;
    let message = if len == 0 {
        "native dynamic variable access has zero-length storage; no interpreter fallback".into()
    } else if let Ok(len_i64) = i64::try_from(len) {
        if let Ok(index) = checked_rounded_i64(raw_index) {
            let offset = index.checked_sub(lower);
            if offset.is_some_and(|offset| offset >= 0 && offset < len_i64) {
                "native dynamic variable access missing variable storage; no interpreter fallback"
                    .into()
            } else {
                dynamic_variable_bounds_error(index, lower, len_i64)
            }
        } else {
            // Neither of these is a declared-bounds violation, and reporting
            // one as if it were names the wrong cause: the declared bounds are
            // not what an index outside the representable range fell foul of.
            // `vm::executor::array_slot` separates the two and this is the same
            // separation, in the same words, so one module reads the same on
            // either route.
            iterate_dependent = !raw_index.is_finite();
            if iterate_dependent {
                format!(
                    "native dynamic variable access: runtime array index must be finite, got {raw_index}; no interpreter fallback"
                )
            } else {
                format!(
                    "native dynamic variable access: runtime array index {raw_index} rounds outside the signed 64-bit index range; no interpreter fallback"
                )
            }
        }
    } else {
        "native dynamic variable length exceeds native bounds range; no interpreter fallback".into()
    };
    set_native_context_classified_ptr(ctx, iterate_dependent, message);
    0.0
}

/// Check a canonical SSA array selection without reading mutable variable storage.
#[unsafe(export_name = "rspice_checked_array_index_native")]
pub extern "C" fn rspice_checked_array_index_native(
    raw: f64,
    ctx: *const EvalContext,
    len: usize,
    lower: i64,
) -> f64 {
    match checked_array_slot(raw, 0, len, lower) {
        Ok(offset) => offset as f64,
        Err(_) => rspice_native_dynamic_variable_error(raw, ctx, len, lower),
    }
}

fn dynamic_variable_offset(raw_index: f64, len_i64: i64, lower: i64) -> Option<usize> {
    let len = usize::try_from(len_i64).ok()?;
    checked_array_slot(raw_index, 0, len, lower).ok()
}

fn dynamic_variable_bounds_error(
    index: impl std::fmt::Display,
    lower: i64,
    len_i64: i64,
) -> String {
    let upper = (i128::from(lower) + i128::from(len_i64) - 1)
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX));
    format!(
        "native dynamic variable access: array index {index} outside declared bounds [{lower}:{upper}]; no interpreter fallback"
    )
}

unsafe extern "C" fn table_second_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    table_id: usize,
) -> f64 {
    unsafe {
        table_apply(
            operands,
            ctx,
            table_id,
            crate::codegen::TableDerivative::Second,
        )
    }
}

unsafe extern "C" fn table_third_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    table_id: usize,
) -> f64 {
    unsafe {
        table_apply(
            operands,
            ctx,
            table_id,
            crate::codegen::TableDerivative::Third,
        )
    }
}

/// The marshaller writes exactly the count encoded by operand_array_call.
unsafe extern "C" fn table_grid_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    if ctx.is_null() || operands.is_null() {
        set_native_context_error_ptr(ctx, "missing table grid operands or context");
        return 0.0;
    }
    let ctx = unsafe { &*ctx };
    let slot = descriptor & ((1 << 27) - 1);
    let count = (descriptor >> 27) & 31;
    let orders = ((descriptor as u64) >> 32) as u32;
    if ctx.lookup_tables.is_null() || slot >= ctx.lookup_tables_len {
        set_native_context_error(ctx, "missing table grid storage");
        return 0.0;
    }
    let table = unsafe { &*ctx.lookup_tables.add(slot) };
    let Some(grid) = table
        .grid
        .as_ref()
        .filter(|grid| grid.controls.len() == count)
    else {
        set_native_context_error(ctx, "inconsistent table grid dimensions");
        return 0.0;
    };
    match grid.evaluate(
        unsafe { std::slice::from_raw_parts(operands, count) },
        orders,
    ) {
        Ok(value) => value,
        Err(err) => {
            ctx.record_invalid_numeric_result(err);
            0.0
        }
    }
}

pub(crate) fn table_derivative_helper(
    order: crate::codegen::TableDerivative,
) -> unsafe extern "C" fn(*const f64, *const EvalContext, usize) -> f64 {
    use crate::codegen::TableDerivative;
    match order {
        TableDerivative::First => rspice_table_derivative_apply_native,
        TableDerivative::Second => table_second_derivative_native,
        TableDerivative::Third => table_third_derivative_native,
    }
}

/// An operator derivative that names the column it differentiates along
/// ([`crate::jit::expr::NativeOp::FramedDerivative`]): `operands` holds
/// the operator's own operands, then the encoded column
/// ([`crate::vm::encode_derivative_column`]), and `packed` the operator and its slot
/// ([`crate::jit::expr::FramedOperator::pack`]).
///
/// Under a periodic frame that lists the site the frame records the input's
/// and the parameter's derivatives along the column and supplies the
/// output's tangent, exactly as the interpreter's frame does; anywhere else
/// the operator's own derivative helper runs on the leading operands. A
/// small-signal tape comes before the frame, but not along a noise process,
/// whose gains stop at the operators the analysis solves the equations of.
///
/// # Safety
/// `operands` points to the operator's operands and the column, and `ctx`
/// to a live evaluation context whose frame pointer is null or borrowed from
/// the owning `VmContext` for exactly this dispatch.
#[unsafe(export_name = "rspice_framed_derivative_native")]
pub unsafe extern "C" fn rspice_framed_derivative_native(
    operands: *const f64,
    ctx: *const EvalContext,
    packed: usize,
) -> f64 {
    use crate::jit::expr::FramedOperator;
    let Some((operator, slot)) = FramedOperator::unpack(packed) else {
        set_native_context_error_ptr(ctx, "native framed derivative names no operator");
        return 0.0;
    };
    let column =
        || crate::vm::decode_derivative_column(unsafe { *operands.add(operator.operands()) });
    if !operands.is_null()
        && let Some(context) = unsafe { ctx.as_ref() }
        && let Some(frame) = unsafe { context.periodic_frame.as_mut() }
        && let Some(site) = if context.small_signal_tape.is_null() {
            frame.site(operator.kind(), slot)
        } else if matches!(column(), crate::vm::DerivativeColumn::Noise(_)) {
            frame.solved_site(operator.kind(), slot)
        } else {
            None
        }
    {
        let operands = unsafe { std::slice::from_raw_parts(operands, operator.operands() + 1) };
        let column = column();
        return match operator {
            FramedOperator::Ddt => {
                if !operands[0].is_finite() || !operands[1].is_finite() {
                    return nonfinite_native_integration_value(
                        context,
                        "ddt derivative",
                        slot,
                        "operands must be finite",
                    );
                }
                frame.derivative(site, column, operands[1], 0.0)
            }
            FramedOperator::Idt => {
                if operands[..3].iter().any(|value| !value.is_finite()) {
                    return nonfinite_native_integration_value(
                        context,
                        "integral derivative",
                        slot,
                        "operands must be finite",
                    );
                }
                frame.derivative(site, column, operands[1], operands[2])
            }
            FramedOperator::IdtMod => {
                if operands[..6].iter().any(|value| !value.is_finite()) {
                    return nonfinite_native_integration_value(
                        context,
                        "idtmod derivative",
                        slot,
                        "operands must be finite",
                    );
                }
                // Between wraps the wrapped value moves with its integral,
                // and a modulus that moves marks the site as a moving
                // initial condition marks an `idt`'s.
                frame.derivative(site, column, operands[3], operands[5])
            }
            FramedOperator::Laplace => frame.derivative(site, column, operands[0], 0.0),
            FramedOperator::AbsDelay | FramedOperator::AbsDelayMax => {
                frame.derivative(site, column, operands[1], operands[3])
            }
            // A second-order action carries no first-order tangent.
            FramedOperator::AbsDelayMixed | FramedOperator::AbsDelayMixedMax => 0.0,
        };
    }
    unsafe {
        match operator {
            FramedOperator::Ddt => {
                let column = operands
                    .as_ref()
                    .map_or(f64::NAN, |_| *operands.add(operator.operands()));
                let column = crate::vm::decode_derivative_column(column);
                ddt_derivative_along(operands, ctx, slot, column)
            }
            FramedOperator::Idt => rspice_idt_derivative_state_native(operands, ctx, slot),
            FramedOperator::IdtMod => rspice_idtmod_derivative_state_native(operands, ctx, slot),
            FramedOperator::Laplace => rspice_laplace_derivative_native(
                operands.as_ref().copied().unwrap_or(f64::NAN),
                ctx,
                slot,
            ),
            FramedOperator::AbsDelay => rspice_absdelay_derivative_native(operands, ctx, slot),
            FramedOperator::AbsDelayMax => {
                rspice_absdelay_derivative_max_native(operands, ctx, slot)
            }
            FramedOperator::AbsDelayMixed => {
                rspice_absdelay_mixed_derivative_native(operands, ctx, slot)
            }
            FramedOperator::AbsDelayMixedMax => {
                rspice_absdelay_mixed_derivative_max_native(operands, ctx, slot)
            }
        }
    }
}

macro_rules! call_helpers {
    ($($helper:ident),* $(,)?) => {
        /// Every function compiled code may call, in a fixed order.
        ///
        /// A stored native image names its call targets by position in this
        /// list, because their addresses move with every process that loads
        /// this library.
        #[cfg_attr(
            not(any(target_arch = "x86_64", target_arch = "aarch64")),
            allow(dead_code)
        )]
        pub(crate) fn call_helper_addresses() -> &'static [usize] {
            static ADDRESSES: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
            ADDRESSES.get_or_init(|| vec![$($helper as *const () as usize),*])
        }

        #[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
        pub(super) const CALL_HELPER_NAMES: &[&str] = &[$(stringify!($helper)),*];
    };
}

/// # Safety
/// The generated call owns `count` initialized operands and a live dispatch
/// frame, with exclusive access to its tape for the duration of this call.
#[unsafe(export_name = "rspice_tangent_product_native")]
pub unsafe extern "C" fn rspice_tangent_product_native(
    operands: *const f64,
    ctx: *const EvalContext,
    count: usize,
) -> f64 {
    let Some(product) = crate::jit::tangent_products::from_count(count) else {
        return f64::NAN;
    };
    if operands.is_null() {
        return f64::NAN;
    }
    // SAFETY: the operand-array call descriptor validates this exact length.
    let operands = unsafe { std::slice::from_raw_parts(operands, count) };
    // SAFETY: only the current dispatch has access to this frame and tape.
    if let Some(ctx) = unsafe { ctx.as_ref() }
        && let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) }
        && let Some(seed) = tape.product(product, operands)
    {
        return seed;
    }
    product.evaluate(operands)
}

/// # Safety
/// The generated call owns two initialized operands and the current frame,
/// including exclusive access to the active tape.
#[unsafe(export_name = "rspice_tangent_compare_native")]
pub unsafe extern "C" fn rspice_tangent_compare_native(
    operands: *const f64,
    ctx: *const EvalContext,
    descriptor: usize,
) -> f64 {
    if operands.is_null() {
        return f64::NAN;
    }
    // SAFETY: the operand-array call descriptor requires exactly two operands.
    let (left, right) = unsafe { (*operands, *operands.add(1)) };
    let Some(value) = crate::jit::tangent_products::compare(descriptor, left, right) else {
        return f64::NAN;
    };
    // SAFETY: only the current dispatch has access to this frame and tape.
    if let Some(ctx) = unsafe { ctx.as_ref() }
        && let Some(tape) = unsafe { small_signal_tape(ctx.small_signal_tape) }
    {
        return tape.readback(value);
    }
    value
}

// Append new helpers and their definitions in the same order so the
// stored call positions of existing helpers remain stable on both targets.
call_helpers!(
    rspice_tasks_enabled_operands_native,
    rspice_task_guard_operands_native,
    rspice_finish_operands_native,
    rspice_system_call_native,
    rspice_system_output_native,
    rspice_output_operands_native,
    rspice_simparam_native,
    rspice_evaluation_state_native,
    rspice_evaluation_state_dynamic_native,
    rspice_checked_value_native,
    rspice_discrete_value_native,
    record_analog_counter_native,
    rspice_finish_native,
    rspice_task_guard_native,
    rspice_native_loop_poll,
    rspice_native_non_finite_contribution_error,
    rspice_native_limit_state_values_error,
    rspice_native_limit_state_values_bounds_error,
    rspice_native_limit_state_initialized_error,
    rspice_native_limit_state_bounds_error,
    rspice_limiter_previous_native,
    rspice_limiter_store_native,
    rspice_default_limit_native,
    rspice_native_current_probe_error,
    rspice_native_prior_current_error,
    rspice_native_param_given_error,
    rspice_native_port_connected_error,
    rspice_table_lookup_native,
    rspice_table_derivative_apply_native,
    rspice_idtmod_wrap,
    rspice_limexp,
    rspice_limited_exp,
    rspice_exp,
    rspice_log,
    rspice_log10,
    rspice_sin,
    rspice_cos,
    rspice_tan,
    rspice_sinh,
    rspice_cosh,
    rspice_tanh,
    rspice_asinh,
    rspice_acosh,
    rspice_atanh,
    rspice_expm1,
    rspice_ln1p,
    rspice_asin,
    rspice_acos,
    rspice_atan,
    rspice_floor,
    rspice_ceil,
    rspice_pow,
    rspice_atan2,
    rspice_hypot,
    rspice_product_ratio_native,
    rspice_sum_products_div_native,
    rspice_mod,
    rspice_remainder_quotient,
    rspice_exp_tail,
    rspice_integer_operation_native,
    rspice_laplace_step_native,
    rspice_laplace_derivative_native,
    rspice_zi_step_native,
    rspice_zi_derivative_native,
    rspice_ddt_state_native,
    rspice_ddt_derivative_native,
    rspice_idt_state_native,
    rspice_idtmod_state_native,
    rspice_idt_derivative_state_native,
    rspice_idtmod_derivative_state_native,
    rspice_idt_jacobian_native,
    rspice_timer_state_native,
    rspice_transition_state_native,
    rspice_transition_derivative_native,
    rspice_slew_state_native,
    rspice_slew_derivative_native,
    rspice_absdelay_state_native,
    rspice_absdelay_state_max_native,
    rspice_absdelay_derivative_native,
    rspice_absdelay_derivative_max_native,
    rspice_absdelay_mixed_derivative_native,
    rspice_absdelay_mixed_derivative_max_native,
    rspice_cross_state_native,
    rspice_above_state_native,
    rspice_last_crossing_state_native,
    rspice_dynamic_variable_slot_native,
    rspice_native_dynamic_variable_error,
    rspice_checked_array_index_native,
    table_second_derivative_native,
    table_third_derivative_native,
    table_grid_native,
    rspice_framed_derivative_native,
    rspice_tangent_product_native,
    rspice_tangent_compare_native,
);

#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
mod tests {
    use super::{
        EvalContext, INTEGER_CAST_DESCRIPTOR, NativeRuntimeStatus, integer_binary_descriptor,
        rspice_above_state_native, rspice_absdelay_derivative_max_native,
        rspice_absdelay_derivative_native, rspice_absdelay_state_max_native,
        rspice_absdelay_state_native, rspice_cross_state_native, rspice_ddt_derivative_native,
        rspice_ddt_state_native, rspice_dynamic_variable_slot_native, rspice_idt_state_native,
        rspice_integer_operation_native, rspice_laplace_derivative_native,
        rspice_laplace_step_native, rspice_last_crossing_state_native,
        rspice_limiter_previous_native, rspice_limiter_store_native,
        rspice_native_dynamic_variable_error, rspice_slew_state_native, rspice_table_lookup_native,
        rspice_timer_state_native, rspice_transition_derivative_native,
        rspice_transition_state_native, rspice_zi_step_native,
    };
    use crate::codegen::LookupTable;
    use crate::integer_runtime::IntegerBinaryOperation;
    use crate::vm::{CrossDetector, DelayBuffer, SlewFilter, TransitionFilter};
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn eval_context_layout_matches_x64_jit_offsets() {
        assert_eq!(offset_of!(EvalContext, voltages), 0);
        assert_eq!(offset_of!(EvalContext, internal_voltages), 8);
        assert_eq!(offset_of!(EvalContext, params), 16);
        assert_eq!(offset_of!(EvalContext, branch_currents), 24);
        assert_eq!(offset_of!(EvalContext, branch_currents_len), 32);
        assert_eq!(offset_of!(EvalContext, currents), 40);
        assert_eq!(offset_of!(EvalContext, currents_len), 48);
        assert_eq!(offset_of!(EvalContext, num_terminals), 56);
        assert_eq!(offset_of!(EvalContext, port_connected), 64);
        assert_eq!(offset_of!(EvalContext, port_connected_len), 72);
        assert_eq!(offset_of!(EvalContext, temperature), 80);
        assert_eq!(offset_of!(EvalContext, time), 88);
        assert_eq!(offset_of!(EvalContext, timestep), 96);
        assert_eq!(offset_of!(EvalContext, state_prev), 104);
        assert_eq!(offset_of!(EvalContext, state_values), 112);
        assert_eq!(offset_of!(EvalContext, state_initialized), 120);
        assert_eq!(offset_of!(EvalContext, state_initialized_len), 128);
        assert_eq!(offset_of!(EvalContext, lookup_tables), 136);
        assert_eq!(offset_of!(EvalContext, lookup_tables_len), 144);
        assert_eq!(offset_of!(EvalContext, laplace_filters), 152);
        assert_eq!(offset_of!(EvalContext, laplace_filters_len), 160);
        assert_eq!(offset_of!(EvalContext, param_given), 168);
        assert_eq!(offset_of!(EvalContext, param_given_len), 176);
        assert_eq!(offset_of!(EvalContext, branch_unknowns), 184);
        assert_eq!(offset_of!(EvalContext, analysis_type), 192);
        assert_eq!(offset_of!(EvalContext, analysis_phase), 193);
        assert_eq!(offset_of!(EvalContext, multiplicity), 200);
        assert_eq!(offset_of!(EvalContext, zi_filters), 208);
        assert_eq!(offset_of!(EvalContext, zi_filters_len), 216);
        assert_eq!(offset_of!(EvalContext, transition_filters), 224);
        assert_eq!(offset_of!(EvalContext, transition_filters_len), 232);
        assert_eq!(offset_of!(EvalContext, slew_filters), 240);
        assert_eq!(offset_of!(EvalContext, slew_filters_len), 248);
        assert_eq!(offset_of!(EvalContext, delay_buffers), 256);
        assert_eq!(offset_of!(EvalContext, delay_buffers_len), 264);
        assert_eq!(offset_of!(EvalContext, cross_detectors), 272);
        assert_eq!(offset_of!(EvalContext, cross_detectors_len), 280);
        assert_eq!(offset_of!(EvalContext, state_prev_len), 288);
        assert_eq!(offset_of!(EvalContext, state_values_len), 296);
        assert_eq!(offset_of!(EvalContext, timer_event_bound), 304);
        assert_eq!(offset_of!(EvalContext, analysis_initial_step), 312);
        assert_eq!(offset_of!(EvalContext, analysis_final_step), 313);
        assert_eq!(offset_of!(EvalContext, state_older), 320);
        assert_eq!(offset_of!(EvalContext, state_older_len), 328);
        assert_eq!(offset_of!(EvalContext, state_derivatives), 336);
        assert_eq!(offset_of!(EvalContext, state_derivatives_len), 344);
        assert_eq!(offset_of!(EvalContext, state_derivatives_prev), 352);
        assert_eq!(offset_of!(EvalContext, state_derivatives_prev_len), 360);
        assert_eq!(offset_of!(EvalContext, integration_derivative_scale), 368);
        assert_eq!(
            offset_of!(EvalContext, integration_previous_value_scale),
            376
        );
        assert_eq!(offset_of!(EvalContext, integration_older_value_scale), 384);
        assert_eq!(
            offset_of!(EvalContext, integration_previous_derivative_scale),
            392
        );
        assert_eq!(offset_of!(EvalContext, integration_active), 400);
        assert_eq!(offset_of!(EvalContext, limiter_active), 408);
        assert_eq!(offset_of!(EvalContext, limiting_enabled), 416);
        assert_eq!(offset_of!(EvalContext, runtime_status), 424);
        assert_eq!(offset_of!(EvalContext, state_candidate_valid), 456);
        assert_eq!(offset_of!(EvalContext, state_candidate_valid_len), 464);
        assert_eq!(offset_of!(EvalContext, state_older_candidate), 472);
        assert_eq!(offset_of!(EvalContext, state_older_candidate_len), 480);
        assert_eq!(offset_of!(EvalContext, prelude_slots), 488);
        assert_eq!(offset_of!(EvalContext, prelude_slots_len), 496);
        assert_eq!(offset_of!(EvalContext, analog_effects), 504);
        assert_eq!(offset_of!(EvalContext, simulation_parameters), 512);
        assert_eq!(offset_of!(NativeRuntimeStatus, failed), 0);
        assert_eq!(
            NativeRuntimeStatus::failed_offset(),
            offset_of!(NativeRuntimeStatus, failed)
        );
        assert_eq!(offset_of!(EvalContext, static_dae_probe), 520);
        assert_eq!(offset_of!(EvalContext, idtmod_origins), 528);
        assert_eq!(offset_of!(EvalContext, state_integration), 536);
        assert_eq!(offset_of!(EvalContext, evaluation_state_inputs), 544);
        assert_eq!(offset_of!(EvalContext, evaluation_state_inputs_len), 552);
        assert_eq!(offset_of!(EvalContext, analog_occurrences), 560);
        assert_eq!(offset_of!(EvalContext, event_deferral), 568);
        assert_eq!(offset_of!(EvalContext, analog_system), 576);
        assert_eq!(offset_of!(EvalContext, analog_files), 584);
        assert_eq!(offset_of!(EvalContext, thermal_voltage_per_kelvin), 592);
        assert_eq!(offset_of!(EvalContext, small_signal_tape), 600);
        assert_eq!(offset_of!(EvalContext, periodic_frame), 608);
        assert_eq!(offset_of!(EvalContext, charge_ledger), 616);
        assert_eq!(offset_of!(EvalContext, gear_derivatives), 624);
        assert_eq!(offset_of!(EvalContext, timer_accepted_time), 632);
        assert_eq!(offset_of!(EvalContext, timer_firings), 640);
        assert_eq!(size_of::<EvalContext>(), 648);
        assert_eq!(align_of::<EvalContext>(), 8);
    }

    #[test]
    fn integration_helpers_validate_every_history_buffer_length() {
        let operand = [1.0];

        for missing in [
            "older",
            "derivatives",
            "previous derivatives",
            "candidate status",
            "older candidate",
        ] {
            let previous = [0.0];
            let older = [0.0];
            let previous_derivatives = [0.0];
            let mut values = [0.0];
            let mut derivatives = [0.0];
            let mut initialized = [0_u8];
            let mut candidate_valid = [0_u8];
            let mut older_candidate = [0.0];
            let mut ctx = empty_eval_context();
            ctx.state_prev = previous.as_ptr();
            ctx.state_prev_len = previous.len();
            ctx.state_older = older.as_ptr();
            ctx.state_older_len = older.len();
            ctx.state_values = values.as_mut_ptr();
            ctx.state_values_len = values.len();
            ctx.state_derivatives = derivatives.as_mut_ptr();
            ctx.state_derivatives_len = derivatives.len();
            ctx.state_derivatives_prev = previous_derivatives.as_ptr();
            ctx.state_derivatives_prev_len = previous_derivatives.len();
            ctx.state_initialized = initialized.as_mut_ptr();
            ctx.state_initialized_len = initialized.len();
            ctx.state_candidate_valid = candidate_valid.as_mut_ptr();
            ctx.state_candidate_valid_len = candidate_valid.len();
            ctx.state_older_candidate = older_candidate.as_mut_ptr();
            ctx.state_older_candidate_len = older_candidate.len();
            match missing {
                "older" => ctx.state_older_len = 0,
                "derivatives" => ctx.state_derivatives_len = 0,
                "previous derivatives" => ctx.state_derivatives_prev_len = 0,
                "candidate status" => ctx.state_candidate_valid_len = 0,
                "older candidate" => ctx.state_older_candidate_len = 0,
                _ => unreachable!(),
            }
            ctx.clear_runtime_error();

            let value = unsafe { rspice_ddt_state_native(operand.as_ptr(), &ctx, 0) };

            assert_eq!(value.to_bits(), 0.0_f64.to_bits(), "{missing}");
            let error = ctx
                .take_runtime_error()
                .unwrap_or_else(|| panic!("{missing} length must hard-fail"));
            assert!(
                error.contains("ddt") && error.contains("invalid state storage"),
                "{missing}: unexpected error: {error}"
            );
        }
    }

    #[test]
    fn native_integration_helpers_publish_only_speculative_candidate_status() {
        let previous = [0.0];
        let older = [0.0];
        let previous_derivatives = [0.0];
        let mut values = [0.0];
        let mut derivatives = [0.0];
        let mut initialized = [0_u8];
        let mut candidate_valid = [0_u8];
        let mut older_candidate = [0.0];
        let mut ctx = empty_eval_context();
        ctx.state_prev = previous.as_ptr();
        ctx.state_prev_len = previous.len();
        ctx.state_older = older.as_ptr();
        ctx.state_older_len = older.len();
        ctx.state_values = values.as_mut_ptr();
        ctx.state_values_len = values.len();
        ctx.state_derivatives = derivatives.as_mut_ptr();
        ctx.state_derivatives_len = derivatives.len();
        ctx.state_derivatives_prev = previous_derivatives.as_ptr();
        ctx.state_derivatives_prev_len = previous_derivatives.len();
        ctx.state_initialized = initialized.as_mut_ptr();
        ctx.state_initialized_len = initialized.len();
        ctx.state_candidate_valid = candidate_valid.as_mut_ptr();
        ctx.state_candidate_valid_len = candidate_valid.len();
        ctx.state_older_candidate = older_candidate.as_mut_ptr();
        ctx.state_older_candidate_len = older_candidate.len();
        ctx.integration_active = 1;
        ctx.integration_derivative_scale = 1.0;
        ctx.integration_previous_value_scale = 1.0;

        let first = [2.0, 10.0];
        assert_eq!(
            unsafe { rspice_idt_state_native(first.as_ptr(), &ctx, 0) }.to_bits(),
            12.0_f64.to_bits()
        );
        assert_eq!(initialized[0], 0, "accepted state must remain untouched");
        assert_eq!(candidate_valid[0], 1);
        assert_eq!(older_candidate[0].to_bits(), 10.0_f64.to_bits());

        candidate_valid[0] = 0;
        let rejected_retry = [3.0, 20.0];
        assert_eq!(
            unsafe { rspice_idt_state_native(rejected_retry.as_ptr(), &ctx, 0) }.to_bits(),
            23.0_f64.to_bits()
        );
        assert_eq!(initialized[0], 0);
        assert_eq!(candidate_valid[0], 1);
        assert_eq!(older_candidate[0].to_bits(), 20.0_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());

        let before = (values, derivatives, older_candidate);
        for invalid in [[f64::NAN, 20.0], [3.0, f64::INFINITY]] {
            candidate_valid[0] = 1;
            unsafe { rspice_idt_state_native(invalid.as_ptr(), &ctx, 0) };
            assert!(ctx.take_runtime_error().unwrap().contains("must be finite"));
            assert_eq!(
                candidate_valid[0],
                crate::vm::INTEGRATION_CANDIDATE_FAILED,
                "failed retry must invalidate the candidate"
            );
            assert_eq!((values, derivatives, older_candidate), before);
            assert_eq!(initialized[0], 0);
        }
    }

    /// The native twin of the interpreter's operating-point test: a static
    /// solve stamps nothing for a `ddt`, so its charge and the charge's
    /// derivative do not fail the trial there, and the site keeps no
    /// candidate; a transient step still refuses the same charge.
    #[test]
    fn a_static_solve_does_not_refuse_a_nonfinite_ddt_charge() {
        let previous = [0.0];
        let older = [0.0];
        let previous_derivatives = [0.0];
        let mut values = [0.0];
        let mut derivatives = [0.0];
        let mut initialized = [0_u8];
        let mut candidate_valid = [0_u8];
        let mut older_candidate = [0.0];
        let mut ctx = empty_eval_context();
        ctx.state_prev = previous.as_ptr();
        ctx.state_prev_len = previous.len();
        ctx.state_older = older.as_ptr();
        ctx.state_older_len = older.len();
        ctx.state_values = values.as_mut_ptr();
        ctx.state_values_len = values.len();
        ctx.state_derivatives = derivatives.as_mut_ptr();
        ctx.state_derivatives_len = derivatives.len();
        ctx.state_derivatives_prev = previous_derivatives.as_ptr();
        ctx.state_derivatives_prev_len = previous_derivatives.len();
        ctx.state_initialized = initialized.as_mut_ptr();
        ctx.state_initialized_len = initialized.len();
        ctx.state_candidate_valid = candidate_valid.as_mut_ptr();
        ctx.state_candidate_valid_len = candidate_valid.len();
        ctx.state_older_candidate = older_candidate.as_mut_ptr();
        ctx.state_older_candidate_len = older_candidate.len();
        ctx.clear_runtime_error();

        let charge = [f64::INFINITY];
        let derivative = [f64::INFINITY, f64::NAN];
        assert_eq!(
            unsafe { rspice_ddt_state_native(charge.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            unsafe { rspice_ddt_derivative_native(derivative.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        assert!(ctx.take_runtime_error().is_none());
        assert_eq!(candidate_valid[0], crate::vm::INTEGRATION_CANDIDATE_NONE);
        assert_eq!(values[0].to_bits(), 0.0_f64.to_bits());

        ctx.integration_active = 1;
        ctx.integration_derivative_scale = 1.0;
        ctx.integration_previous_value_scale = 1.0;
        unsafe { rspice_ddt_state_native(charge.as_ptr(), &ctx, 0) };
        assert!(
            ctx.take_runtime_error()
                .is_some_and(|error| error.contains("must be finite")),
            "a transient step refuses the charge"
        );
        assert_eq!(candidate_valid[0], crate::vm::INTEGRATION_CANDIDATE_FAILED);
    }

    /// The one product a `ddt` derivative takes has the bits of the whole
    /// companion rule, a zero's sign included, under every rule; where the
    /// product is out of range the rule itself answers.
    #[test]
    fn a_ddt_derivative_has_the_bits_of_the_whole_companion_rule() {
        let previous = [0.3];
        let older = [-0.2];
        let previous_derivatives = [4.0];
        let mut values = [0.0];
        let mut derivatives = [0.0];
        let mut older_candidate = [0.0];
        let mut candidate_valid = [1_u8];
        let h = 1.0e-9;
        for (derivative, previous_value, older_value, previous_derivative) in [
            (1.0 / h, 1.0 / h, 0.0, 0.0),
            (2.0 / h, 2.0 / h, 0.0, 1.0),
            (1.5 / h, 2.0 / h, -0.5 / h, 0.0),
        ] {
            for initialized in [0_u8, 1] {
                let mut initialized = [initialized];
                let mut ctx = empty_eval_context();
                ctx.state_prev = previous.as_ptr();
                ctx.state_prev_len = previous.len();
                ctx.state_older = older.as_ptr();
                ctx.state_older_len = older.len();
                ctx.state_values = values.as_mut_ptr();
                ctx.state_values_len = values.len();
                ctx.state_derivatives = derivatives.as_mut_ptr();
                ctx.state_derivatives_len = derivatives.len();
                ctx.state_derivatives_prev = previous_derivatives.as_ptr();
                ctx.state_derivatives_prev_len = previous_derivatives.len();
                ctx.state_initialized = initialized.as_mut_ptr();
                ctx.state_initialized_len = initialized.len();
                ctx.state_candidate_valid = candidate_valid.as_mut_ptr();
                ctx.state_candidate_valid_len = candidate_valid.len();
                ctx.state_older_candidate = older_candidate.as_mut_ptr();
                ctx.state_older_candidate_len = older_candidate.len();
                ctx.analysis_type = 2;
                ctx.integration_active = 1;
                ctx.integration_derivative_scale = derivative;
                ctx.integration_previous_value_scale = previous_value;
                ctx.integration_older_value_scale = older_value;
                ctx.integration_previous_derivative_scale = previous_derivative;
                for direction in [
                    0.0, -0.0, 1.3e-12, -2.5, 5.0e-324, -5.0e-324, 1.0e-318, 1.0e300, -1.0e300,
                ] {
                    candidate_valid[0] = crate::vm::INTEGRATION_CANDIDATE_VALID;
                    let operands = [1.0, direction];
                    let taken = unsafe { rspice_ddt_derivative_native(operands.as_ptr(), &ctx, 0) };
                    let refused = ctx.take_runtime_error();
                    match rspice_veriloga_runtime::evaluate_generated_ddt_derivative(
                        super::integration_coefficients(&ctx).into(),
                        initialized[0] != 0,
                        direction,
                    ) {
                        Ok(whole) => {
                            assert_eq!(taken.to_bits(), whole.to_bits(), "{direction:e}");
                            assert!(refused.is_none(), "{refused:?}");
                        }
                        Err(error) => assert!(
                            refused.is_some_and(|refused| refused.contains(&error.to_string())),
                            "{direction:e}: {error}"
                        ),
                    }
                }
            }
        }
    }

    #[test]
    fn named_limiter_helpers_bypass_state_outside_limited_newton() {
        let mut ctx = empty_eval_context();
        ctx.limiting_enabled = 0;
        ctx.clear_runtime_error();

        assert_eq!(
            unsafe { rspice_limiter_previous_native(3.5, &ctx, usize::MAX) }.to_bits(),
            3.5_f64.to_bits()
        );
        let operands = [3.5, 9.0];
        assert_eq!(
            unsafe { rspice_limiter_store_native(operands.as_ptr(), &ctx, usize::MAX) }.to_bits(),
            3.5_f64.to_bits()
        );
        assert!(
            ctx.take_runtime_error().is_none(),
            "probe and small-signal limiter bypass must not require state storage"
        );
    }

    #[test]
    fn default_limiter_helper_rejects_invalid_steps_without_publishing() {
        use super::rspice_default_limit_native;
        let mut value = [0.0];
        let mut initialized = [1_u8];
        let mut active = 0_u8;
        let mut previous = [0.0];
        let mut status = [0_u8];
        let mut ctx = empty_eval_context();
        ctx.state_older_candidate = previous.as_mut_ptr();
        ctx.state_older_candidate_len = 1;
        ctx.state_candidate_valid = status.as_mut_ptr();
        ctx.state_candidate_valid_len = 1;
        ctx.state_values = value.as_mut_ptr();
        ctx.state_values_len = 1;
        ctx.state_initialized = initialized.as_mut_ptr();
        ctx.state_initialized_len = 1;
        ctx.limiter_active = &mut active;
        ctx.limiting_enabled = 1;
        for step in [-1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                unsafe { rspice_default_limit_native([1.0, step].as_ptr(), &ctx, 0) },
                0.0
            );
            assert!(
                ctx.take_runtime_error()
                    .unwrap()
                    .contains("finite nonnegative step")
            );
            assert_eq!(value, [0.0]);
            assert_eq!(active, 0);
        }
        assert_eq!(
            unsafe { rspice_default_limit_native([1.0, 0.25].as_ptr(), &ctx, 0) },
            0.25
        );
        assert_eq!(value, [0.25]);
        assert_eq!(active, 1);
        for (history_len, status_len) in [(0, 1), (1, 0)] {
            ctx.state_older_candidate_len = history_len;
            ctx.state_candidate_valid_len = status_len;
            assert_eq!(
                unsafe { rspice_default_limit_native([2.0, 0.25].as_ptr(), &ctx, 0) },
                0.0
            );
            assert!(
                ctx.take_runtime_error()
                    .unwrap()
                    .contains("iteration history storage")
            );
            assert_eq!(
                value,
                [0.25],
                "incomplete storage cannot publish a candidate"
            );
        }
        ctx.state_older_candidate_len = 1;
        ctx.state_candidate_valid_len = 1;
        ctx.limiting_enabled = 0;
        assert_eq!(
            unsafe { rspice_default_limit_native([2.0, -1.0].as_ptr(), &ctx, usize::MAX) },
            2.0
        );
        assert_eq!(value, [0.25]);
        assert_eq!(active, 1);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn named_limiter_helpers_publish_state_and_convergence() {
        let mut state_values = [0.0_f64];
        let mut state_initialized = [0_u8];
        let mut limiter_active = 0_u8;
        let mut previous = [0.0];
        let mut status = [0_u8];
        let mut ctx = empty_eval_context();
        ctx.state_older_candidate = previous.as_mut_ptr();
        ctx.state_older_candidate_len = 1;
        ctx.state_candidate_valid = status.as_mut_ptr();
        ctx.state_candidate_valid_len = 1;
        ctx.state_values = state_values.as_mut_ptr();
        ctx.state_values_len = state_values.len();
        ctx.state_initialized = state_initialized.as_mut_ptr();
        ctx.state_initialized_len = state_initialized.len();
        ctx.limiter_active = &mut limiter_active;
        ctx.limiting_enabled = 1;

        assert_eq!(
            unsafe { rspice_limiter_previous_native(3.5, &ctx, 0) }.to_bits(),
            3.5_f64.to_bits()
        );
        let changed = [3.5, 4.0];
        assert_eq!(
            unsafe { rspice_limiter_store_native(changed.as_ptr(), &ctx, 0) }.to_bits(),
            4.0_f64.to_bits()
        );
        assert_eq!(state_values[0].to_bits(), 4.0_f64.to_bits());
        assert_eq!(state_initialized[0], 1);
        assert_eq!(limiter_active, 1);

        limiter_active = 0;
        let unchanged = [4.0, 4.0];
        assert_eq!(
            unsafe { rspice_limiter_store_native(unchanged.as_ptr(), &ctx, 0) }.to_bits(),
            4.0_f64.to_bits()
        );
        assert_eq!(limiter_active, 0);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn table_lookup_helper_records_runtime_error_for_missing_storage() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();
        let value = unsafe { rspice_table_lookup_native(1.0, &ctx, 0) };
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing table storage must hard-fail");
        assert!(error.contains("table storage"), "{error}");
        assert!(error.contains("no interpreter fallback"), "{error}");
    }

    #[test]
    fn table_lookup_helper_records_runtime_error_for_out_of_range_table_id() {
        let table = [LookupTable::from_data(vec![0.0, 1.0], vec![2.0, 4.0])];
        let mut ctx = empty_eval_context();
        ctx.lookup_tables = table.as_ptr();
        ctx.lookup_tables_len = table.len();
        ctx.clear_runtime_error();
        let value = unsafe { rspice_table_lookup_native(1.0, &ctx, 1) };
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("out-of-range table id must hard-fail");
        assert!(error.contains("outside table length"), "{error}");
        assert!(error.contains("no interpreter fallback"), "{error}");
    }

    #[test]
    fn integration_jacobians_freeze_at_small_signal_points() {
        use rspice_veriloga_runtime::AnalogAnalysisPhase;
        let mut ctx = empty_eval_context();
        ctx.integration_active = 1;
        ctx.integration_derivative_scale = 2.0;
        let operands = [2.0];
        for analysis in [0, 1, 2, 3] {
            for phase in [
                AnalogAnalysisPhase::Point,
                AnalogAnalysisPhase::Equilibrium,
                AnalogAnalysisPhase::Nodeset,
            ] {
                ctx.analysis_type = analysis;
                ctx.analysis_phase = phase;
                let integrates = !matches!(analysis, 1 | 3) || phase.is_equilibrium();
                assert_eq!(
                    unsafe { super::rspice_idt_jacobian_native(operands.as_ptr(), &ctx, 0) },
                    if integrates { 1.0 } else { 0.0 },
                    "idt analysis {analysis}, phase {phase:?}",
                );
                assert!(ctx.take_runtime_error().is_none());
            }
        }
    }

    #[test]
    fn native_helper_records_failure_in_its_evaluation_context() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let value = unsafe { rspice_laplace_step_native(1.25, &ctx, 0) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("native helper must publish failure to its dispatch context");
        assert!(error.contains("Laplace") && error.contains("filter storage"));
        assert!(
            ctx.take_runtime_error().is_none(),
            "dispatch error retrieval must clear the context status"
        );
    }

    #[test]
    fn laplace_native_helper_seeds_inactive_transient_equilibrium_on_acceptance() {
        let mut filters = [crate::laplace::StateSpaceFilter::integrator(1.0)
            .expect("first-order low-pass realization")];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.timestep = 0.0;
        ctx.integration_active = 0;
        ctx.laplace_filters = filters.as_mut_ptr();
        ctx.laplace_filters_len = filters.len();

        filters[0].begin_evaluation();
        assert_eq!(unsafe { rspice_laplace_step_native(4.0, &ctx, 0) }, 4.0);
        assert_eq!(filters[0].checkpoint().state, vec![0.0]);

        filters[0].begin_evaluation();
        assert_eq!(unsafe { rspice_laplace_step_native(6.0, &ctx, 0) }, 6.0);
        filters[0].commit();
        assert_eq!(filters[0].checkpoint().state, vec![6.0]);

        ctx.timestep = 0.5;
        ctx.integration_active = 1;
        ctx.integration_derivative_scale = 2.0;
        ctx.integration_previous_value_scale = 2.0;
        filters[0].begin_evaluation();
        let first_step = unsafe { rspice_laplace_step_native(2.0, &ctx, 0) };
        assert!((first_step - (14.0 / 3.0)).abs() <= 1.0e-12);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn laplace_native_derivative_helper_is_exact_read_only_and_checked() {
        let mut filters =
            [
                crate::laplace::StateSpaceFilter::from_transfer_function(&[1.0], &[1.0, 1.0])
                    .expect("valid first-order Laplace filter"),
            ];
        let mut ctx = empty_eval_context();
        ctx.laplace_filters = filters.as_mut_ptr();
        ctx.laplace_filters_len = filters.len();

        let initial = filters[0].checkpoint();
        assert_eq!(
            unsafe { rspice_laplace_derivative_native(2.0, &ctx, 0) }.to_bits(),
            2.0_f64.to_bits(),
            "non-transient derivative uses the DC action"
        );
        assert_eq!(filters[0].checkpoint(), initial);

        ctx.analysis_type = 2;
        ctx.timestep = 0.5;
        ctx.integration_active = 1;
        ctx.integration_derivative_scale = 2.0;
        ctx.integration_previous_value_scale = 2.0;
        let transient = unsafe { rspice_laplace_derivative_native(2.0, &ctx, 0) };
        assert!((transient - (2.0 / 3.0)).abs() <= 1.0e-15);
        assert_eq!(filters[0].checkpoint(), initial);
        assert!(ctx.take_native_runtime_error().is_none());

        let underflow = unsafe { rspice_laplace_derivative_native(f64::from_bits(1), &ctx, 0) };
        assert_eq!(underflow.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_native_runtime_error()
            .expect("unrepresentable derivative must publish a typed runtime error");
        assert_eq!(
            error.kind,
            super::NativeRuntimeErrorKind::InvalidNumericResult
        );
        assert!(error.message.contains("input action is not representable"));
        assert_eq!(filters[0].checkpoint(), initial);
    }

    #[test]
    fn laplace_native_helpers_follow_trapezoidal_and_gear2_coefficients() {
        let mut filters = [crate::laplace::StateSpaceFilter::integrator(1.0)
            .expect("first-order low-pass realization")];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.integration_active = 1;
        ctx.laplace_filters = filters.as_mut_ptr();
        ctx.laplace_filters_len = filters.len();

        ctx.integration_derivative_scale = 4.0;
        ctx.integration_previous_value_scale = 4.0;
        ctx.integration_older_value_scale = 0.0;
        ctx.integration_previous_derivative_scale = 1.0;
        filters[0].begin_evaluation();
        let trap_gain = unsafe { rspice_laplace_derivative_native(1.0, &ctx, 0) };
        assert!((trap_gain - 0.2).abs() <= 8.0 * f64::EPSILON);
        let trap = unsafe { rspice_laplace_step_native(2.0, &ctx, 0) };
        assert!((trap - 0.4).abs() <= 8.0 * f64::EPSILON);
        filters[0].commit();

        ctx.integration_derivative_scale = 3.0;
        ctx.integration_previous_value_scale = 4.0;
        ctx.integration_older_value_scale = -1.0;
        ctx.integration_previous_derivative_scale = 0.0;
        filters[0].begin_evaluation();
        let gear_gain = unsafe { rspice_laplace_derivative_native(1.0, &ctx, 0) };
        assert!((gear_gain - 0.25).abs() <= 8.0 * f64::EPSILON);
        let gear = unsafe { rspice_laplace_step_native(3.0, &ctx, 0) };
        assert!((gear - 1.15).abs() <= 16.0 * f64::EPSILON);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn zi_native_helper_records_runtime_error_for_missing_storage() {
        let ctx = empty_eval_context();
        let operands = [1.0, 1.0, 1.0, 0.0, 1.25, 0.0];
        let descriptor = crate::codegen::ZiRuntimeLayout::unit_coefficients(0)
            .native_descriptor()
            .expect("unit Zi descriptor");

        let value = unsafe { rspice_zi_step_native(operands.as_ptr(), &ctx, descriptor) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing native zi storage must record an error");
        assert!(
            error.contains("zi") && error.contains("filter storage"),
            "error must identify the missing zi storage, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn timer_native_helper_matches_vm_events() {
        let periodic = [1.0, 0.5, 0.0, 1.0];

        let mut timer_bound = f64::INFINITY;
        let mut ctx = EvalContext {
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
            analysis_type: 2,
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
            timer_event_bound: &mut timer_bound,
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
        };

        assert_eq!(
            unsafe { rspice_timer_state_native(periodic.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(timer_bound.to_bits(), 1.0_f64.to_bits());

        timer_bound = f64::INFINITY;
        ctx.timestep = 1.0;
        ctx.time = 1.0;
        assert_eq!(
            unsafe { rspice_timer_state_native(periodic.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "periodic timer should fire at its first scheduled event"
        );
        assert_eq!(timer_bound.to_bits(), 1.5_f64.to_bits());

        timer_bound = f64::INFINITY;
        ctx.timestep = 0.5;
        ctx.time = 1.5;
        assert_eq!(
            unsafe { rspice_timer_state_native(periodic.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "periodic timer should fire at every positive period"
        );
        assert_eq!(timer_bound.to_bits(), 2.0_f64.to_bits());

        let one_shot = [1.0, 0.0, 0.0, 1.0];
        timer_bound = f64::INFINITY;
        ctx.time = 1.0;
        ctx.timestep = 1.0;
        assert_eq!(
            unsafe { rspice_timer_state_native(one_shot.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "zero-period timer must fire once"
        );
        assert!(timer_bound.is_infinite());

        let disabled = [1.0, 0.5, 0.0, 0.0];
        timer_bound = f64::INFINITY;
        assert_eq!(
            unsafe { rspice_timer_state_native(disabled.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits(),
            "disabled timer must not fire"
        );
        assert!(timer_bound.is_infinite());
    }

    #[test]
    fn timer_native_helper_is_inactive_outside_transient() {
        let timer = [0.0, 0.0, 0.0, 1.0];
        let mut timer_bound = f64::INFINITY;
        let mut ctx = empty_eval_context();
        ctx.timer_event_bound = &mut timer_bound;

        for analysis_type in [0, 1, 3, 4] {
            ctx.analysis_type = analysis_type;
            timer_bound = f64::INFINITY;
            assert_eq!(
                unsafe { rspice_timer_state_native(timer.as_ptr(), &ctx, 0) }.to_bits(),
                0.0_f64.to_bits(),
                "analysis {analysis_type}"
            );
            assert!(timer_bound.is_infinite());
            assert!(ctx.take_runtime_error().is_none());
        }

        ctx.analysis_type = 2;
        assert_eq!(
            unsafe { rspice_timer_state_native(timer.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits()
        );
    }

    #[test]
    fn zi_native_helper_publishes_exact_absolute_event_time() {
        let operands = [1.0, 1.0, 1.0, 0.9, 2.0, 0.0];
        let layout = crate::codegen::ZiRuntimeLayout::unit_coefficients(0);
        let descriptor = layout.native_descriptor().expect("unit Zi descriptor");
        let mut filters =
            [
                crate::zfilter::ZiFilter::new_with_timing(vec![1.0], vec![1.0], 1.0, 0.9)
                    .expect("valid Zi timing"),
            ];
        let mut timer_bound = f64::INFINITY;
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.time = 0.2;
        ctx.zi_filters = filters.as_mut_ptr();
        ctx.zi_filters_len = filters.len();
        ctx.timer_event_bound = &mut timer_bound;

        let recomposed = ctx.time + (0.9 - ctx.time);
        assert_ne!(
            recomposed.to_bits(),
            0.9_f64.to_bits(),
            "fixture must expose subtraction/addition drift"
        );
        assert_eq!(
            unsafe { rspice_zi_step_native(operands.as_ptr(), &ctx, descriptor) }.to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(timer_bound.to_bits(), 0.9_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());
        let before = format!("{filters:?}");
        timer_bound = f64::INFINITY;
        ctx.static_dae_probe = 1;
        assert_eq!(
            unsafe { rspice_zi_step_native(operands.as_ptr(), &ctx, descriptor) },
            0.0
        );
        assert!(
            timer_bound.is_infinite(),
            "static observations do not publish events"
        );
        assert_eq!(format!("{filters:?}"), before);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn transition_native_helper_records_runtime_error_for_invalid_pointers() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let missing_operands = unsafe { rspice_transition_state_native(std::ptr::null(), &ctx, 0) };

        assert_eq!(missing_operands.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("invalid native transition operands must record an error");
        assert!(
            error.contains("transition") && error.contains("operands"),
            "error must identify the invalid transition operands, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn transition_native_helper_passes_input_through_in_small_signal_analysis() {
        let operands = [1.25, 0.2, 0.4, 0.4];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 1;
        ctx.clear_runtime_error();

        let value = unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 7) };

        assert_eq!(value.to_bits(), 1.25_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn transition_native_helper_hard_fails_missing_transient_storage() {
        let operands = [1.0, 0.2, 0.4, 0.4];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.clear_runtime_error();

        let value = unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 0) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing transition storage must hard-fail");
        assert!(
            error.contains("transition") && error.contains("filter storage"),
            "error must identify missing transition storage, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn transition_native_helper_uses_vm_transition_filter_state() {
        let operands = [1.0, 0.2, 0.4, 0.4];
        let mut filters = [TransitionFilter::default()];
        filters[0]
            .eval_operating_point(0.0, 0.0, 0.2, 0.4, 0.4)
            .unwrap();
        filters[0].promote_operating_point_candidate();
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.transition_filters = filters.as_mut_ptr();
        ctx.transition_filters_len = filters.len();
        ctx.clear_runtime_error();

        ctx.time = 1.0;
        assert_eq!(
            unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        filters[0].commit();

        ctx.time = 1.4;
        let mid = unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 0) };
        assert!((mid - 0.5).abs() < 1.0e-12, "mid transition: {mid}");
        filters[0].commit();

        ctx.time = 1.6;
        let done = unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 0) };
        assert!((done - 1.0).abs() < 1.0e-12, "done transition: {done}");
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn transition_native_helper_rejects_invalid_timing_without_clamping() {
        let operands = [1.0, -0.2, 0.4, 0.4];
        let mut filters = [TransitionFilter::default()];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.transition_filters = filters.as_mut_ptr();
        ctx.transition_filters_len = filters.len();
        ctx.clear_runtime_error();

        assert_eq!(
            unsafe { rspice_transition_state_native(operands.as_ptr(), &ctx, 0) },
            0.0
        );
        let error = ctx
            .take_runtime_error()
            .expect("negative transition timing must set the native error channel");
        assert!(
            error.contains("delay") && error.contains("non-negative"),
            "{error}"
        );
    }

    #[test]
    fn transition_native_derivative_is_branch_exact_and_read_only() {
        let mut filters = [TransitionFilter::default()];
        filters[0]
            .eval_operating_point(0.0, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        filters[0].promote_operating_point_candidate();
        let accepted = filters[0].checkpoint();
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.time = 1.0;
        ctx.transition_filters = filters.as_mut_ptr();
        ctx.transition_filters_len = filters.len();

        let delayed = [1.0, 3.0, 1.0, 2.0, 2.0];
        assert_eq!(
            unsafe { rspice_transition_derivative_native(delayed.as_ptr(), &ctx, 0) },
            0.0
        );
        let ramp = [1.0, 3.0, 0.0, 2.0, 2.0];
        assert_eq!(
            unsafe { rspice_transition_derivative_native(ramp.as_ptr(), &ctx, 0) },
            0.0
        );
        let instantaneous = [1.0, 3.0, 0.0, 0.0, 0.0];
        assert_eq!(
            unsafe { rspice_transition_derivative_native(instantaneous.as_ptr(), &ctx, 0) },
            3.0
        );
        assert_eq!(filters[0].checkpoint(), accepted);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn transition_native_derivative_is_unity_in_small_signal_analysis() {
        let operands = [1.0, 3.0, 5.0, 2.0, 2.0];
        let mut ctx = empty_eval_context();
        for analysis_type in [0, 1, 3, 4] {
            ctx.analysis_type = analysis_type;
            ctx.clear_runtime_error();
            assert_eq!(
                unsafe { rspice_transition_derivative_native(operands.as_ptr(), &ctx, 0) },
                3.0,
                "analysis {analysis_type}"
            );
            assert!(ctx.take_runtime_error().is_none());
        }
    }

    #[test]
    fn slew_native_helper_records_runtime_error_for_invalid_pointers() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let missing_operands = unsafe { rspice_slew_state_native(std::ptr::null(), &ctx, 0) };

        assert_eq!(missing_operands.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("invalid native slew operands must record an error");
        assert!(
            error.contains("slew") && error.contains("operands"),
            "error must identify the invalid slew operands, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn slew_native_helper_is_read_only_in_ac_and_noise() {
        let operands = [1.25, 2.0, -2.0];
        for analysis_type in [1, 3] {
            let mut filters = [SlewFilter::default()];
            let mut ctx = empty_eval_context();
            ctx.analysis_type = analysis_type;
            ctx.slew_filters = filters.as_mut_ptr();
            ctx.slew_filters_len = filters.len();
            ctx.clear_runtime_error();

            let value = unsafe { rspice_slew_state_native(operands.as_ptr(), &ctx, 0) };

            assert_eq!(value.to_bits(), 1.25_f64.to_bits());
            assert!(filters[0].validate_checkpoint_ready().is_ok());
            assert!(!filters[0].checkpoint().initialized);
            assert!(ctx.take_runtime_error().is_none());
        }
    }

    #[test]
    fn slew_native_helper_hard_fails_missing_transient_storage() {
        let operands = [1.0, 2.0, -2.0];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.clear_runtime_error();

        let value = unsafe { rspice_slew_state_native(operands.as_ptr(), &ctx, 0) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing slew storage must hard-fail");
        assert!(
            error.contains("slew") && error.contains("filter storage"),
            "error must identify missing slew storage, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn slew_native_helper_uses_vm_slew_filter_state() {
        let mut operands = [0.0, 2.0, -2.0];
        let mut filters = [SlewFilter::default()];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.slew_filters = filters.as_mut_ptr();
        ctx.slew_filters_len = filters.len();
        ctx.clear_runtime_error();

        ctx.time = 0.0;
        assert_eq!(
            unsafe { rspice_slew_state_native(operands.as_ptr(), &ctx, 0) },
            0.0
        );
        filters[0].commit();

        operands[0] = 10.0;
        ctx.time = 0.5;
        let mid = unsafe { rspice_slew_state_native(operands.as_ptr(), &ctx, 0) };
        assert!((mid - 1.0).abs() < 1.0e-12, "mid slew: {mid}");
        filters[0].commit();

        ctx.time = 1.0;
        let done = unsafe { rspice_slew_state_native(operands.as_ptr(), &ctx, 0) };
        assert!((done - 2.0).abs() < 1.0e-12, "done slew: {done}");
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn absdelay_native_helper_records_runtime_error_for_invalid_pointers() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let missing_operands = unsafe { rspice_absdelay_state_native(std::ptr::null(), &ctx, 0) };

        assert_eq!(missing_operands.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("invalid native absdelay operands must record an error");
        assert!(
            error.contains("absdelay") && error.contains("operands"),
            "error must identify the invalid absdelay operands, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn absdelay_native_helper_passes_input_through_outside_transient() {
        let mut operands = [1.25, 0.5];
        let mut buffers = [DelayBuffer::default()];
        let mut ctx = empty_eval_context();
        ctx.delay_buffers = buffers.as_mut_ptr();
        ctx.delay_buffers_len = buffers.len();
        ctx.clear_runtime_error();

        let value = unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) };

        assert_eq!(value.to_bits(), 1.25_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());

        buffers[0]
            .commit()
            .expect("accept native fixed-delay definition");
        operands[1] = f64::NAN;
        for analysis_type in [0, 1, 3, 4] {
            ctx.analysis_type = analysis_type;
            let value = unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) };
            assert_eq!(
                value.to_bits(),
                1.25_f64.to_bits(),
                "analysis {analysis_type}"
            );
            assert!(ctx.take_runtime_error().is_none());

            let derivative_operands = [1.25, 3.0, f64::NAN, f64::NAN];
            let derivative =
                unsafe { rspice_absdelay_derivative_native(derivative_operands.as_ptr(), &ctx, 0) };
            assert_eq!(derivative.to_bits(), 3.0_f64.to_bits());
            assert!(ctx.take_runtime_error().is_none());
        }
    }

    #[test]
    fn absdelay_native_helper_hard_fails_missing_transient_storage() {
        let operands = [1.0, 0.5];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.clear_runtime_error();

        let value = unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing absdelay storage must hard-fail");
        assert!(
            error.contains("absdelay") && error.contains("delay-buffer storage"),
            "error must identify missing absdelay storage, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn absdelay_native_helper_uses_vm_delay_buffer_state() {
        let mut operands = [0.0, 0.5];
        let mut buffers = [DelayBuffer::default()];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.delay_buffers = buffers.as_mut_ptr();
        ctx.delay_buffers_len = buffers.len();
        ctx.clear_runtime_error();

        ctx.time = 0.0;
        assert_eq!(
            unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        buffers[0].commit().unwrap();

        ctx.time = 0.5;
        operands[0] = 1.0;
        assert_eq!(
            unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        buffers[0].commit().unwrap();

        ctx.time = 1.0;
        operands[0] = 3.0;
        let delayed = unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) };
        assert!((delayed - 1.0).abs() < 1.0e-12, "delayed: {delayed}");
        buffers[0].commit().unwrap();

        ctx.time = 1.25;
        operands[0] = 5.0;
        let interpolated = unsafe { rspice_absdelay_state_native(operands.as_ptr(), &ctx, 0) };
        assert!(
            (interpolated - 2.0).abs() < 1.0e-12,
            "interpolated delay: {interpolated}"
        );
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn absdelay_native_max_and_derivative_helpers_use_exact_coefficients() {
        let mut buffers = [DelayBuffer::default()];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.delay_buffers = buffers.as_mut_ptr();
        ctx.delay_buffers_len = buffers.len();

        for (time, input) in [(0.0, 0.0), (1.0, 10.0)] {
            ctx.time = time;
            let operands = [input, 0.5, 2.0];
            unsafe { rspice_absdelay_state_max_native(operands.as_ptr(), &ctx, 0) };
            buffers[0].commit().expect("accept absdelay sample");
        }

        ctx.time = 2.0;
        let operands = [20.0, 2.0, 0.5, 3.0, 2.0];
        let derivative =
            unsafe { rspice_absdelay_derivative_max_native(operands.as_ptr(), &ctx, 0) };
        assert_eq!(derivative, -29.0);
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn cross_native_helper_records_runtime_error_for_invalid_pointers() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let missing_operands = unsafe { rspice_cross_state_native(std::ptr::null(), &ctx, 0) };

        assert_eq!(missing_operands.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("invalid native cross operands must record an error");
        assert!(
            error.contains("cross") && error.contains("operands"),
            "error must identify the invalid cross operands, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn cross_native_helper_hard_fails_missing_detector_storage() {
        let operands = [1.0, 1.0, 0.0, 0.0, 1.0];
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let value = unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) };

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("missing cross storage must hard-fail");
        assert!(
            error.contains("cross") && error.contains("detector storage"),
            "error must identify missing cross storage, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn cross_native_helper_uses_vm_detector_state() {
        let mut operands = [-1.0, 1.0, 0.0, 0.0, 1.0];
        let mut detectors = [CrossDetector::default()];
        let mut ctx = empty_eval_context();
        ctx.cross_detectors = detectors.as_mut_ptr();
        ctx.cross_detectors_len = detectors.len();
        ctx.clear_runtime_error();

        ctx.time = 0.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits(),
            "non-transient cross evaluation reports zero but still records history"
        );
        detectors[0].commit();

        ctx.analysis_type = 2;
        ctx.time = 0.5;
        operands[0] = 1.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "rising edge should fire after non-transient history update"
        );
        detectors[0].commit();

        ctx.time = 1.0;
        operands[0] = 2.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits(),
            "steady positive value should not fire repeatedly"
        );

        detectors[0] = CrossDetector::default();
        std::hint::black_box(&detectors);
        operands = [1.0, -1.0, 0.0, 0.0, 1.0];
        ctx.time = 0.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        detectors[0].commit();

        ctx.time = 0.5;
        operands[0] = -1.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "falling edge should obey negative direction"
        );
        assert!(ctx.take_runtime_error().is_none());

        detectors[0] = CrossDetector::default();
        operands = [-1.0, 2.0, 0.0, 0.0, 1.0];
        ctx.time = 0.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        detectors[0].commit();
        operands[0] = 1.0;
        ctx.time = 1.0;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits(),
            "invalid integral direction must not alias a rising event"
        );
        assert!(ctx.take_runtime_error().is_none());

        operands[1] = 0.6;
        assert_eq!(
            unsafe { rspice_cross_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        let error = ctx
            .take_runtime_error()
            .expect("non-integer native direction must fail closed");
        assert!(error.contains("must evaluate to an integer"), "{error}");
    }

    #[test]
    fn above_native_helper_uses_stateful_initial_and_rising_events() {
        let mut operands = [1.0, 0.0, 0.0, 1.0];
        let mut detectors = [CrossDetector::default()];
        let mut ctx = empty_eval_context();
        ctx.cross_detectors = detectors.as_mut_ptr();
        ctx.cross_detectors_len = detectors.len();

        assert_eq!(
            unsafe { rspice_above_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "initial positive value must trigger above"
        );
        detectors[0].commit();

        ctx.time = 1.0;
        assert_eq!(
            unsafe { rspice_above_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits(),
            "steady positive values must not retrigger above"
        );
        operands[0] = -1.0;
        assert_eq!(
            unsafe { rspice_above_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.0_f64.to_bits()
        );
        detectors[0].commit();

        ctx.time = 2.0;
        operands[0] = 1.0;
        assert_eq!(
            unsafe { rspice_above_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            1.0_f64.to_bits(),
            "subsequent rising crossings must trigger above"
        );
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn last_crossing_native_helper_interpolates_accepted_history() {
        let mut operands = [-1.0, 1.0];
        let mut detectors = [CrossDetector::default()];
        let mut ctx = empty_eval_context();
        ctx.analysis_type = 2;
        ctx.cross_detectors = detectors.as_mut_ptr();
        ctx.cross_detectors_len = detectors.len();

        assert_eq!(
            unsafe { rspice_last_crossing_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            (-1.0_f64).to_bits()
        );
        detectors[0].commit();

        ctx.time = 2.0;
        operands[0] = 3.0;
        assert_eq!(
            unsafe { rspice_last_crossing_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.5_f64.to_bits()
        );
        assert_eq!(
            unsafe { rspice_last_crossing_state_native(operands.as_ptr(), &ctx, 0) }.to_bits(),
            0.5_f64.to_bits(),
            "native Newton reevaluation must be idempotent"
        );
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn dynamic_variable_slot_resolver_returns_rounded_slot_without_side_effects() {
        let mut values = [2.0, 4.0, 8.0];

        let slot = unsafe {
            rspice_dynamic_variable_slot_native(2.49, values.as_mut_ptr(), values.len(), 1)
        };

        assert_eq!(slot, unsafe { values.as_mut_ptr().add(1) });

        let slot = unsafe {
            rspice_dynamic_variable_slot_native(4.0, values.as_mut_ptr(), values.len(), 1)
        };

        assert!(slot.is_null());
    }

    #[test]
    fn dynamic_variable_slot_helper_rejects_unsafe_indexes_without_aliasing_storage() {
        for (name, raw_index, lower) in [
            ("nan", f64::NAN, 0),
            ("infinity", f64::INFINITY, 0),
            ("huge finite", 1.0e300, i64::MAX),
        ] {
            let mut values = [2.0];

            let slot = unsafe {
                rspice_dynamic_variable_slot_native(raw_index, values.as_mut_ptr(), 1, lower)
            };

            assert!(slot.is_null(), "{name}");
            assert_eq!(values[0].to_bits(), 2.0_f64.to_bits(), "{name}");
        }
    }

    #[test]
    fn dynamic_variable_error_helper_reports_into_its_dispatch_context() {
        let ctx = empty_eval_context();
        ctx.clear_runtime_error();

        let value = rspice_native_dynamic_variable_error(4.0, &ctx, 3, 1);

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("dynamic variable failure must publish to its dispatch");
        assert!(
            error.contains("array index 4 outside declared bounds [1:3]"),
            "error must preserve array bounds diagnostic, got: {error}"
        );
        assert!(
            error.contains("no interpreter fallback"),
            "error must preserve the native hard-fail contract, got: {error}"
        );
    }

    #[test]
    fn native_runtime_errors_are_isolated_between_contexts_on_one_thread() {
        let failed_ctx = empty_eval_context();
        let clean_ctx = empty_eval_context();

        let value = rspice_native_dynamic_variable_error(4.0, &failed_ctx, 3, 1);

        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        assert!(
            clean_ctx.take_runtime_error().is_none(),
            "a failure must not leak into another evaluation context"
        );
        let error = failed_ctx
            .take_runtime_error()
            .expect("the failing context must retain its own diagnostic");
        assert!(
            error.contains("array index 4 outside declared bounds [1:3]"),
            "unexpected failing-context diagnostic: {error}"
        );
        assert!(
            clean_ctx.take_runtime_error().is_none(),
            "draining the failing context must not alter a clean context"
        );
    }

    #[test]
    fn native_runtime_errors_are_isolated_across_parallel_dispatches() {
        let (dynamic_error, laplace_error, clean_error) = std::thread::scope(|scope| {
            let dynamic = scope.spawn(|| {
                let ctx = empty_eval_context();
                rspice_native_dynamic_variable_error(8.0, &ctx, 8, 0);
                ctx.take_runtime_error()
                    .expect("dynamic-index dispatch must retain its diagnostic")
            });
            let laplace = scope.spawn(|| {
                let ctx = empty_eval_context();
                unsafe { rspice_laplace_step_native(1.0, &ctx, 0) };
                ctx.take_runtime_error()
                    .expect("Laplace dispatch must retain its diagnostic")
            });
            let clean = scope.spawn(|| {
                let ctx = empty_eval_context();
                unsafe { rspice_limiter_previous_native(2.5, &ctx, usize::MAX) };
                ctx.take_runtime_error()
            });
            (
                dynamic.join().expect("dynamic-index dispatch joins"),
                laplace.join().expect("Laplace dispatch joins"),
                clean.join().expect("clean dispatch joins"),
            )
        });

        assert!(
            dynamic_error.contains("array index 8 outside declared bounds [0:7]"),
            "unexpected dynamic-index diagnostic: {dynamic_error}"
        );
        assert!(
            laplace_error.contains("Laplace") && laplace_error.contains("filter storage"),
            "unexpected Laplace diagnostic: {laplace_error}"
        );
        assert!(
            clean_error.is_none(),
            "parallel failures must not contaminate a successful dispatch"
        );
    }

    #[test]
    fn native_runtime_context_recovers_after_error_is_drained() {
        let ctx = empty_eval_context();
        rspice_native_dynamic_variable_error(4.0, &ctx, 3, 1);
        assert!(
            ctx.take_runtime_error().is_some(),
            "fixture must begin with a native runtime failure"
        );

        let value = unsafe { rspice_limiter_previous_native(2.5, &ctx, usize::MAX) };

        assert_eq!(value.to_bits(), 2.5_f64.to_bits());
        assert!(
            ctx.take_runtime_error().is_none(),
            "a successful next dispatch must remain clean after the prior error is drained"
        );
    }

    #[test]
    fn native_integer_helper_matches_signed_32_bit_logical_shift_contract() {
        let ctx = empty_eval_context();
        let operands = [-16.0, 2.0];
        let descriptor = integer_binary_descriptor(IntegerBinaryOperation::Shr);

        let value = unsafe { rspice_integer_operation_native(operands.as_ptr(), &ctx, descriptor) };

        assert_eq!(value.to_bits(), 1_073_741_820.0_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());

        let shifted_out = [-1.0, 32.0];
        let value =
            unsafe { rspice_integer_operation_native(shifted_out.as_ptr(), &ctx, descriptor) };
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        assert!(ctx.take_runtime_error().is_none());
    }

    #[test]
    fn native_integer_helper_rounds_ties_and_reports_invalid_conversions() {
        let ctx = empty_eval_context();
        let half = [-1.5];
        let value = unsafe {
            rspice_integer_operation_native(half.as_ptr(), &ctx, INTEGER_CAST_DESCRIPTOR)
        };
        assert_eq!(value.to_bits(), (-2.0_f64).to_bits());
        assert!(ctx.take_runtime_error().is_none());

        let invalid = [f64::NAN];
        let value = unsafe {
            rspice_integer_operation_native(invalid.as_ptr(), &ctx, INTEGER_CAST_DESCRIPTOR)
        };
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
        let error = ctx
            .take_runtime_error()
            .expect("invalid integer conversion must publish a native error");
        assert_eq!(
            error,
            "Verilog-AMS integer operation failed: \
             integer conversion requires a finite value, got NaN"
        );
    }

    fn empty_eval_context() -> EvalContext {
        EvalContext::empty_for_test()
    }
}
