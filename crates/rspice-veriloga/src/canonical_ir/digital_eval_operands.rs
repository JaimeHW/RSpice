//! What one process instruction does, given its operands.
//!
//! The interpreter and the compiled process kernels (`jit::digital`) both run
//! a process function, and they must agree on every instruction to the bit.
//! So the work an instruction does beyond plain operand arithmetic — resolving
//! a write's target, converting a delay, capturing a wait, reading an array —
//! is written here once, over a [`DigitalOperands`] source, and both call it:
//! the interpreter reads its operands out of its value table, a compiled
//! kernel's helpers out of the kernel's cells.
//!
//! Each function is the interpreter's own code for that instruction, moved
//! rather than rewritten, so the interpreter stays the reference the compiled
//! path is held to.

use super::super::digital::IndexedOrigin;
use super::*;
use crate::semantic::VectorBounds;

/// One operand, borrowed where there is something to borrow.
///
/// The interpreter's table holds whole values and lends them; a kernel's cells
/// hold machine words and build a value on request, which is why the
/// four-state case is a [`Cow`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OperandRef<'v> {
    FourState(Cow<'v, FourStateValue>),
    Integer(i32),
    Real(f64),
    Effect,
}

impl OperandRef<'_> {
    /// Only a procedural wait interprets negative operands as unsigned
    /// time. A transition delay must be nonnegative whether it is a
    /// module path constant or a value sampled at the driver's edge.
    pub(crate) fn scaled_delay(
        &self,
        signed: bool,
        scale: crate::time_scale::ModuleTimeScale,
        precision: i8,
        transition: bool,
    ) -> Result<Option<u64>, &'static str> {
        const NEGATIVE: &str = "A delay cannot be negative; write zero or a positive delay";
        match self {
            Self::Real(value) if transition && *value < 0.0 => Err(NEGATIVE),
            Self::Integer(value) if transition && *value < 0 => Err(NEGATIVE),
            Self::Real(value) => scale.delay_ticks(*value, precision),
            Self::Integer(value) => {
                scale.integer_delay_ticks(*value as i64 as u64, *value < 0, precision)
            }
            Self::FourState(value) => {
                let negative =
                    signed && value.sign_bit() == FourStateBit::One && !value.has_unknown();
                if transition && negative {
                    return Err(NEGATIVE);
                }
                match value.delay_units(signed) {
                    Some(units) => scale.integer_delay_ticks(units, negative, precision),
                    None => Ok(None),
                }
            }
            Self::Effect => unreachable!("a delay operand must be a value"),
        }
    }

    pub(crate) fn into_owned(self) -> DigitalScalar {
        match self {
            Self::FourState(value) => DigitalScalar::FourState(value.into_owned()),
            Self::Integer(value) => DigitalScalar::Integer(value),
            Self::Real(value) => DigitalScalar::Real(value),
            Self::Effect => DigitalScalar::Effect,
        }
    }
}

/// Where an instruction's operands come from.
///
/// Only [`operand`](Self::operand) differs between the two executors; every
/// typed read is defined once here, on top of it.
pub(crate) trait DigitalOperands {
    fn operand(&self, id: ValueId) -> Result<OperandRef<'_>, DigitalEvalError>;

    /// Read a value as four-state. An integer widens to its 32 bits (IEEE
    /// 1364-2005 section 3.2.1); a real is a domain error, because section
    /// 3.7's conversion is an explicit system task.
    fn four_state(&self, id: ValueId) -> Result<Cow<'_, FourStateValue>, DigitalEvalError> {
        match self.operand(id)? {
            OperandRef::FourState(value) => Ok(value),
            OperandRef::Integer(value) => Ok(Cow::Owned(FourStateValue::from_u64(
                32,
                u64::from(value as u32),
            ))),
            OperandRef::Real(_) => Err(DigitalEvalError::MixedValueDomains(id)),
            OperandRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
        }
    }

    /// Read a value as a real, and only as one.
    fn real(&self, id: ValueId) -> Result<f64, DigitalEvalError> {
        match self.operand(id)? {
            OperandRef::Real(value) => Ok(value),
            OperandRef::FourState(_) | OperandRef::Integer(_) => {
                Err(DigitalEvalError::MixedValueDomains(id))
            }
            OperandRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
        }
    }

    /// Read converted design ticks for a wait.
    fn wait_ticks(&self, id: ValueId) -> Result<u64, DigitalEvalError> {
        match self.operand(id)? {
            OperandRef::Integer(value) => {
                u64::try_from(value).map_err(|_| DigitalEvalError::InvalidDelay {
                    value: id,
                    delay: format!("of {value} design ticks"),
                    detail: "converted delay must be nonnegative",
                })
            }
            // Waits consume converted design ticks. DigitalDelayTicks handles
            // the raw expression's X/Z and real conversion before this point.
            OperandRef::FourState(value) => {
                value.to_u64().ok_or(DigitalEvalError::NonIntegerDelay(id))
            }
            // A raw real here is malformed IR: conversion was skipped.
            OperandRef::Real(_) => Err(DigitalEvalError::NonIntegerDelay(id)),
            OperandRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
        }
    }

    /// A select's index: a real rounds, an integer is itself, and a
    /// four-state index with an `x` or `z` bit names nothing.
    fn selection_index(
        &self,
        index: ValueId,
        signed: bool,
    ) -> Result<Option<i64>, DigitalEvalError> {
        Ok(match self.operand(index)? {
            OperandRef::Real(value) => crate::array_index::checked_rounded_i64(value).ok(),
            OperandRef::Integer(value) => Some(i64::from(value)),
            OperandRef::FourState(value) => value.bit_index(signed),
            OperandRef::Effect => return Err(DigitalEvalError::EffectValueRead(index)),
        })
    }

    /// An operand the host keeps past this activation (a call argument, a
    /// resume argument), owned.
    fn argument(&self, id: ValueId) -> Result<DigitalScalar, DigitalEvalError> {
        match self.operand(id)? {
            OperandRef::Effect => Err(DigitalEvalError::EffectValueRead(id)),
            value => Ok(value.into_owned()),
        }
    }

    fn arguments(&self, args: &[ValueId]) -> Result<Vec<DigitalScalar>, DigitalEvalError> {
        args.iter()
            .map(|argument| self.argument(*argument))
            .collect()
    }
}

pub(crate) fn declared_signal(
    plan: &CanonicalDigitalPlan,
    id: DigitalSignalId,
) -> Result<&DigitalSignal, DigitalEvalError> {
    plan.signal(id)
        .ok_or(DigitalEvalError::UndeclaredSignal(id))
}

// ============================================================================
// Write targets
// ============================================================================

pub(crate) fn frame_slot<O: DigitalOperands + ?Sized>(
    ops: &O,
    base: u32,
    index: Option<super::super::cfg::DigitalSlotIndex>,
) -> Result<Option<u32>, DigitalEvalError> {
    let Some(at) = index else {
        return Ok(Some(base));
    };
    Ok(ops
        .selection_index(at.value, at.signed)?
        .and_then(|i| i.checked_sub(at.lower))
        .and_then(|i| u32::try_from(i).ok())
        .filter(|i| *i < at.len)
        .and_then(|i| base.checked_add(i)))
}

/// Invalid memory coordinates read X or the real default. Writes to the
/// same coordinate are ignored. Both executors share the checked mapping.
pub(crate) fn frame_read<O: DigitalOperands + ?Sized>(
    ops: &O,
    slots: &[DigitalScalar],
    id: ValueId,
    base: u32,
    index: Option<super::super::cfg::DigitalSlotIndex>,
) -> Result<DigitalScalar, DigitalEvalError> {
    let missing = DigitalEvalError::UndefinedValue(id);
    if let Some(slot) = frame_slot(ops, base, index)? {
        return slots.get(slot as usize).cloned().ok_or(missing);
    }
    match slots.get(base as usize) {
        Some(DigitalScalar::FourState(bits)) => Ok(DigitalScalar::FourState(
            FourStateValue::splat(bits.width(), FourStateBit::Unknown),
        )),
        Some(DigitalScalar::Real(_)) => Ok(DigitalScalar::Real(0.0)),
        _ => Err(missing),
    }
}

pub(crate) fn array_element<O: DigitalOperands + ?Sized>(
    ops: &O,
    array: super::super::digital::DigitalArrayRef,
    index: ValueId,
    signed: bool,
) -> Result<Option<DigitalSignalId>, DigitalEvalError> {
    Ok(ops
        .selection_index(index, signed)?
        .and_then(|index| array.element(index)))
}

/// Resolve an indexed part-select's run-time base to the constant part it
/// names (IEEE 1364-2005 section 5.2.1). `None` when the base has `x` or
/// `z` bits or names no representable index: such a write has no effect.
pub(crate) fn resolve_indexed_select<O: DigitalOperands + ?Sized>(
    ops: &O,
    select: super::super::digital::DigitalArrayWriteSelect,
    authored: VectorBounds,
) -> Result<Option<super::super::digital::DigitalArrayWriteSelect>, DigitalEvalError> {
    use super::super::digital::DigitalArrayWriteSelect;
    let DigitalArrayWriteSelect::Indexed {
        base,
        signed,
        width,
        ascending,
        ..
    } = select
    else {
        return Ok(Some(select));
    };
    Ok(ops
        .selection_index(base, signed)?
        .and_then(|base| {
            super::super::digital::indexed_part_bounds(authored, base, width, ascending)
        })
        .map(|(msb, lsb)| DigitalArrayWriteSelect::Part { msb, lsb }))
}

/// A dynamic origin denotes one complete packed subarray. Never accept
/// a misaligned address or wrap an unknown index into an adjacent row.
fn origin_offset<O: DigitalOperands + ?Sized>(
    ops: &O,
    origin: IndexedOrigin,
    range: VectorBounds,
) -> Result<Option<u32>, DigitalEvalError> {
    Ok(match origin {
        IndexedOrigin::Whole => Some(0),
        IndexedOrigin::Fixed(offset) => Some(offset),
        IndexedOrigin::Field {
            row,
            offset,
            width,
            stride,
        } => ops
            .selection_index(row, false)?
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| {
                let inner = if stride == 0 { *n } else { *n % stride };
                inner.is_multiple_of(range.width())
                    && inner
                        .checked_add(range.width())
                        .is_some_and(|end| end <= width)
            })
            .and_then(|n| offset.checked_add(n)),
        IndexedOrigin::Dynamic(id) => ops
            .selection_index(id, false)?
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| n.is_multiple_of(range.width()) && n.checked_add(range.width()).is_some()),
    })
}

/// Resolve a field-relative select once, before capturing an NBA or mutating
/// storage. Only the overlapping subsequence of the RHS belongs to the write.
fn member_slice<O: DigitalOperands + ?Sized>(
    ops: &O,
    select: super::super::digital::DigitalArrayWriteSelect,
    range: VectorBounds,
) -> Result<Option<super::super::digital::IndexedSlice>, DigitalEvalError> {
    let super::super::digital::DigitalArrayWriteSelect::Indexed {
        base,
        signed,
        width,
        ascending,
        origin,
    } = select
    else {
        unreachable!()
    };
    let Some(offset) = origin_offset(ops, origin, range)? else {
        return Ok(None);
    };
    Ok(ops.selection_index(base, signed)?.and_then(|base| {
        super::super::digital::indexed_slice(range, base, width, ascending, offset)
    }))
}

pub(crate) fn packed_write_target<O: DigitalOperands + ?Sized>(
    plan: &CanonicalDigitalPlan,
    ops: &O,
    signal: DigitalSignalId,
    bounds: (i64, i64),
    select: super::super::digital::DigitalArrayWriteSelect,
) -> Result<Option<(DigitalWriteTarget, u32)>, DigitalEvalError> {
    use super::super::digital::DigitalArrayWriteSelect;
    let declaration = declared_signal(plan, signal)?;
    let authored = VectorBounds {
        msb: bounds.0,
        lsb: bounds.1,
    };
    let actual = declaration.declared_range();
    if select.origin() != IndexedOrigin::Whole {
        let Some(slice) = member_slice(ops, select, authored)? else {
            return Ok(None);
        };
        let index = |position: u32| {
            let delta = i64::from(position);
            if actual.msb >= actual.lsb {
                actual.lsb.checked_add(delta)
            } else {
                actual.lsb.checked_sub(delta)
            }
            .ok_or(DigitalEvalError::InvalidWriteTarget(signal))
        };
        let end = slice
            .storage
            .checked_add(slice.width - 1)
            .filter(|&bit| bit < declaration.width)
            .ok_or(DigitalEvalError::InvalidWriteTarget(signal))?;
        let select = DigitalWriteSelect::Part {
            msb: index(end)?,
            lsb: index(slice.storage)?,
        };
        return Ok(Some((DigitalWriteTarget { signal, select }, slice.operand)));
    }
    let position = |index: i64| {
        if authored.msb >= authored.lsb {
            i128::from(index) - i128::from(authored.lsb)
        } else {
            i128::from(authored.lsb) - i128::from(index)
        }
    };
    let translate = |index: i64| {
        let offset = position(index);
        let index = if actual.msb >= actual.lsb {
            i128::from(actual.lsb) + offset
        } else {
            i128::from(actual.lsb) - offset
        };
        i64::try_from(index).map_err(|_| DigitalEvalError::InvalidWriteTarget(signal))
    };
    let Some(select) = resolve_indexed_select(ops, select, authored)? else {
        return Ok(None);
    };
    let select = match select {
        DigitalArrayWriteSelect::Whole => DigitalWriteSelect::Whole,
        DigitalArrayWriteSelect::Bit { index, signed } => {
            let Some(index) = ops
                .selection_index(index, signed)?
                .filter(|index| authored.contains(*index))
            else {
                return Ok(None);
            };
            DigitalWriteSelect::Bit(translate(index)?)
        }
        DigitalArrayWriteSelect::Part { msb, lsb } => {
            let left = position(msb);
            let right = position(lsb);
            if left.max(right) < 0 || left.min(right) >= i128::from(declaration.width) {
                return Ok(None);
            }
            DigitalWriteSelect::Part {
                msb: translate(msb)?,
                lsb: translate(lsb)?,
            }
        }
        DigitalArrayWriteSelect::Indexed { .. } => unreachable!("resolved to a part above"),
    };
    Ok(Some((DigitalWriteTarget { signal, select }, 0)))
}

pub(crate) fn array_write_target<O: DigitalOperands + ?Sized>(
    plan: &CanonicalDigitalPlan,
    ops: &O,
    array: super::super::digital::DigitalArrayRef,
    index: ValueId,
    signed: bool,
    bounds: (i64, i64),
    select: super::super::digital::DigitalArrayWriteSelect,
) -> Result<Option<(DigitalWriteTarget, u32)>, DigitalEvalError> {
    match array_element(ops, array, index, signed)? {
        Some(signal) => packed_write_target(plan, ops, signal, bounds, select),
        None => Ok(None),
    }
}

// ============================================================================
// Writes
// ============================================================================

fn clipped_rhs(value: &FourStateValue, offset: u32, width: u32) -> FourStateValue {
    let low = i64::from(offset);
    digital_value::part_select(value, low + i64::from(width) - 1, low)
}

pub(crate) fn blocking_write<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    ops: &O,
    (target, offset): (&DigitalWriteTarget, u32),
    value: ValueId,
) -> Result<DigitalScalar, DigitalEvalError> {
    if declared_signal(plan, target.signal)?.kind.is_real() {
        let value = ops.real(value)?;
        environment.write_real_signal(target.signal, value);
    } else {
        let value = ops.four_state(value)?;
        if offset == 0 {
            apply_write(plan, environment, target, &value)?;
        } else {
            let width = target_width(declared_signal(plan, target.signal)?, &target.select)?;
            apply_write(
                plan,
                environment,
                target,
                &clipped_rhs(&value, offset, width),
            )?;
        }
    }
    Ok(DigitalScalar::Effect)
}

pub(crate) fn nonblocking_write<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    ops: &O,
    (target, offset): (&DigitalWriteTarget, u32),
    value: ValueId,
    region: DigitalSchedulingRegion,
    wait: Option<DigitalWaitRequest>,
) -> Result<DigitalScalar, DigitalEvalError> {
    // Both the scalar target and resized RHS are captured at encounter time.
    let signal = declared_signal(plan, target.signal)?;
    let value = if signal.kind.is_real() {
        DigitalUpdate::Real(ops.real(value)?)
    } else {
        let width = target_width(signal, &target.select)?;
        let value = ops.four_state(value)?;
        let mut value = if offset == 0 {
            value.resized(width)
        } else {
            clipped_rhs(&value, offset, width)
        };
        // Capture the converted RHS before the scheduler observes, queues
        // or checkpoints the update. The source retains its four states.
        if signal.kind.is_two_state() {
            value.coerce_two_state();
        }
        DigitalUpdate::FourState(value)
    };
    environment.defer_update(DigitalDeferredUpdate {
        target: target.clone(),
        value,
        region,
        wait,
    });
    Ok(DigitalScalar::Effect)
}

/// One continuous driver's contribution, resized and gated.
pub(crate) fn driver_write<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    ops: &O,
    driver: DigitalDriverId,
    target: &DigitalWriteTarget,
    value: ValueId,
    enable: Option<ValueId>,
) -> Result<DigitalScalar, DigitalEvalError> {
    // One write node for both domains. What the driven net carries is a
    // property of the net, and the plan already recorded it — reading it here
    // is what keeps `assign` one construct rather than two that could drift
    // apart.
    let signal = declared_signal(plan, target.signal)?;
    if signal.kind.is_real() {
        let value = ops.real(value)?;
        environment.drive_real_signal(DigitalRealDrive { driver, value });
        return Ok(DigitalScalar::Effect);
    }
    // Resized here for the same reason a nonblocking update is: section
    // 5.2.1's width belongs to the assignment, and the assignment is here.
    // What the kernel later does with the contribution cannot recover a width
    // it was not given.
    let width = target_width(signal, &target.select)?;
    let mut value = ops.four_state(value)?.resized(width);
    // A gated driver's enable rides one bit above its data.
    if let Some(enable) = enable {
        let enable = ops.four_state(enable)?.bit(0);
        value = value.resized(width + 1);
        value.set_bit(width, enable);
    }
    environment.drive_signal(DigitalDrive {
        driver,
        target: target.clone(),
        value,
    });
    Ok(DigitalScalar::Effect)
}

// ============================================================================
// Waits
// ============================================================================

/// The executor state a wait capture reads and recycles.
pub(crate) struct WaitCapture<'a> {
    pub(crate) plan: &'a CanonicalDigitalPlan,
    pub(crate) process: DigitalProcessId,
    pub(crate) routine: Option<DigitalRoutineId>,
    pub(crate) function: &'a CfgFunction,
    /// The spare sensitivity list the next suspension fills.
    pub(crate) terms: &'a mut Vec<DigitalSensitivityTerm>,
    /// Event-expression programs, prepared once per expression.
    pub(crate) event_programs: &'a mut HashMap<
        (DigitalProcessId, Option<DigitalRoutineId>, ValueId),
        Arc<DigitalEventProgram>,
    >,
}

/// Evaluate a wait's operands into the request a kernel subscribes with.
/// `None` lets an isolated activation or a zero repeat go straight on.
pub(crate) fn capture_wait<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    cx: &mut WaitCapture<'_>,
    ops: &O,
    wait: &DigitalWait,
    environment: &E,
) -> Result<Option<DigitalWaitRequest>, DigitalEvalError> {
    Ok(Some(match wait {
        DigitalWait::Startup if !environment.stage_static_initializers() => return Ok(None),
        DigitalWait::Startup => DigitalWaitRequest::Startup,
        DigitalWait::Repeat {
            count,
            event,
            cycle,
        } => {
            let mut count_value = super::super::digital_value::DigitalEventCount::new(
                ops.four_state(*count)?.into_owned(),
            );
            use super::super::cfg::DigitalRepeatMode;
            // A procedural ##0 waits only if this slot has no sample yet.
            // An off-edge drive starts counting at the next clocking event.
            if (*cycle == DigitalRepeatMode::ClockingDrive
                || (*cycle == DigitalRepeatMode::CycleDelay && count_value.is_zero()))
                && let DigitalWait::Event(terms) = event.as_ref()
                && let [term] = terms.as_slice()
                && !environment.clocking_triggered(term.signal)
                && !count_value.include_next_event()
            {
                return Err(DigitalEvalError::InvalidRepeatCount {
                    value: *count,
                    detail: "clock cycle count exceeds supported width".into(),
                });
            }
            if count_value.is_zero() {
                return Ok(None);
            }
            if !matches!(
                event.as_ref(),
                DigitalWait::Event(_) | DigitalWait::Expressions(_)
            ) {
                return Err(DigitalEvalError::InvalidRepeatCount {
                    value: *count,
                    detail: "repeat requires one event control".into(),
                });
            }
            let event =
                capture_wait(cx, ops, event, environment)?.expect("non-repeated event wait");
            DigitalWaitRequest::Repeated {
                count: count_value,
                event: Box::new(event),
            }
        }
        DigitalWait::Event(terms) => {
            let mut spare = std::mem::take(cx.terms);
            spare.clone_from(terms);
            DigitalWaitRequest::Event(spare)
        }
        DigitalWait::Expressions(terms) => {
            DigitalWaitRequest::Expressions(capture_event_expressions(cx, ops, terms)?)
        }
        DigitalWait::Call { routine, .. } => {
            return Err(DigitalEvalError::InvalidRoutineCall {
                routine: *routine,
                detail: "a task enable is not an event control",
            });
        }
        DigitalWait::Fork { .. } | DigitalWait::Disable { .. } => {
            return Err(DigitalEvalError::InvalidEventExpression {
                value: ValueId::from(0usize),
                detail: "a fork or a disable is not an event control".into(),
            });
        }
        DigitalWait::Delay(delay) => DigitalWaitRequest::Delay(ops.wait_ticks(*delay)?),
    }))
}

fn capture_event_expressions<O: DigitalOperands + ?Sized>(
    cx: &mut WaitCapture<'_>,
    ops: &O,
    terms: &[DigitalEventExpression],
) -> Result<DigitalExpressionWait, DigitalEvalError> {
    let mut states = Vec::with_capacity(terms.len());
    let mut dependencies = std::collections::BTreeSet::new();
    for term in terms {
        let key = (cx.process, cx.routine, term.value);
        let program = match cx.event_programs.get(&key) {
            Some(program) => Arc::clone(program),
            None => {
                let program = Arc::new(
                    DigitalEventProgram::prepare(cx.function, term.value).map_err(|detail| {
                        DigitalEvalError::InvalidEventExpression {
                            value: term.value,
                            detail,
                        }
                    })?,
                );
                cx.event_programs.insert(key, Arc::clone(&program));
                program
            }
        };
        dependencies.extend(program.dependencies.iter().copied());
        if let Some(selection) = term.assignment {
            let range = selection.array.cell_range().ok_or_else(|| {
                DigitalEvalError::InvalidEventExpression {
                    value: term.value,
                    detail: "invalid analog assignment-event array extent".into(),
                }
            })?;
            dependencies.extend(range.map(DigitalSignalId::new));
        }
        states.push(DigitalExpressionState {
            term: *term,
            previous: ops.operand(term.value)?.into_owned(),
            program,
        });
    }
    Ok(DigitalExpressionWait {
        frame: None,
        plan_identity: cx.plan.content_identity,
        process: cx.process,
        routine: cx.routine,
        states,
        dependencies: dependencies.into_iter().collect(),
    })
}

// ============================================================================
// Instructions
// ============================================================================

pub(crate) fn repeat_count<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    input: ValueId,
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let value = match ops.operand(input)? {
        OperandRef::Real(value) => {
            let count = crate::integer_runtime::real_to_integer(value).map_err(|error| {
                DigitalEvalError::InvalidRepeatCount {
                    value: id,
                    detail: error.to_string(),
                }
            })?;
            FourStateValue::from_u64(32, count.max(0) as u64)
        }
        OperandRef::Integer(value) => {
            FourStateValue::from_u64(32, value as u32 as u64).repeat_count(signed)
        }
        OperandRef::FourState(value) => value.repeat_count(signed),
        OperandRef::Effect => return Err(DigitalEvalError::EffectValueRead(input)),
    };
    Ok(DigitalScalar::FourState(value))
}

pub(crate) fn delay_ticks<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    input: ValueId,
    signed: bool,
    scale: crate::time_scale::ModuleTimeScale,
    precision: i8,
    process: super::super::digital::DigitalProcessKind,
) -> Result<DigitalScalar, DigitalEvalError> {
    let operand = ops.operand(input)?;
    if matches!(operand, OperandRef::Effect) {
        return Err(DigitalEvalError::EffectValueRead(input));
    }
    let transition = process == super::super::digital::DigitalProcessKind::ContinuousAssign;
    let ticks = operand
        .scaled_delay(signed, scale, precision, transition)
        .and_then(|ticks| match ticks {
            Some(ticks) => Ok(ticks),
            // A driver must provide a representable transition. A procedural
            // delay instead suspends for the longest count on overflow.
            None if transition => Err("transition delay exceeds the scheduler time range"),
            None => Ok(u64::MAX),
        })
        .map_err(|detail| DigitalEvalError::InvalidDelay {
            value: id,
            delay: match &operand {
                OperandRef::Real(value) => value.to_string(),
                OperandRef::Integer(value) => value.to_string(),
                OperandRef::FourState(value) => value.spelling(),
                OperandRef::Effect => unreachable!("an effect is refused above"),
            },
            detail,
        })?;
    Ok(DigitalScalar::FourState(FourStateValue::from_u64(
        64, ticks,
    )))
}

pub(crate) fn driver_query<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    ops: &O,
    environment: &E,
    id: ValueId,
    query: super::super::digital::DigitalDriverQuery,
    port: DigitalSignalId,
    index: ValueId,
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let index = if query.takes_index() {
        ops.selection_index(index, signed)?
            .and_then(|i| u64::try_from(i).ok())
    } else {
        Some(0)
    };
    let value = environment
        .driver_query(port, query, index)
        .map_err(|detail| DigitalEvalError::DriverAccess { value: id, detail })?;
    if value.width() != query.bit_width() {
        return Err(DigitalEvalError::DriverAccess {
            value: id,
            detail: format!(
                "{} answered {} bits where it returns {}",
                query.name(),
                value.width(),
                query.bit_width()
            ),
        });
    }
    Ok(DigitalScalar::FourState(value))
}

/// The number of drivers of the net a resolution function is resolving (IEEE
/// 1800-2017 section 6.6.7).
pub(crate) fn resolver_driver_count<E: DigitalEnvironment + ?Sized>(
    environment: &E,
) -> DigitalScalar {
    let count = environment.resolution_driver_count();
    DigitalScalar::FourState(FourStateValue::from_u64(
        32,
        u32::try_from(count).unwrap_or(i32::MAX as u32).into(),
    ))
}

pub(crate) fn resolver_driver<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    ops: &O,
    environment: &E,
    index: ValueId,
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let offset = ops
        .selection_index(index, signed)?
        .and_then(|i| usize::try_from(i).ok());
    Ok(environment.resolution_driver_value(offset))
}

/// `$time`, `$stime` and `$realtime` use the active frame's unit. `$abstime` is in seconds.
pub(crate) fn time_query<E: DigitalEnvironment + ?Sized>(
    environment: &E,
    plan: &CanonicalDigitalPlan,
    time_scale: crate::time_scale::ModuleTimeScale,
    query: super::super::digital::DigitalTimeQuery,
) -> Result<DigitalScalar, DigitalEvalError> {
    let clock = environment
        .read_clock()
        .ok_or(DigitalEvalError::ClockUnavailable)?;
    clock_value(clock, plan, time_scale, query)
}

/// Resolve a simulator time query in the declaring scope, including a
/// deferred diagnostic with no active procedural environment.
pub fn clock_value(
    clock: super::DigitalClock,
    plan: &CanonicalDigitalPlan,
    time_scale: crate::time_scale::ModuleTimeScale,
    query: super::super::digital::DigitalTimeQuery,
) -> Result<DigitalScalar, DigitalEvalError> {
    use super::super::digital::DigitalTimeQuery;
    if !clock.absolute_seconds.is_finite() || clock.absolute_seconds < 0.0 {
        return Err(DigitalEvalError::InvalidClock);
    }
    let divisor = time_scale
        .ticks_per_unit(plan.timing.precision_exponent)
        .map_err(|_| DigitalEvalError::InvalidClock)?;
    match query {
        DigitalTimeQuery::AbsoluteTime => Ok(DigitalScalar::Real(clock.absolute_seconds)),
        DigitalTimeQuery::RealTime => {
            // Above 2^53 a cast can round away the very tick that changes
            // the rounded quotient. Both 32-bit halves and every allowed
            // divisor (10^0 through 10^17) are exactly representable.
            let units = if clock.tick <= 1 << 53 || divisor == 1 {
                clock.tick as f64 / divisor as f64
            } else {
                let high = (clock.tick >> 32) as f64;
                let low = f64::from(clock.tick as u32);
                rspice_veriloga_runtime::arithmetic::sum_products_ratio(
                    [(high, 4_294_967_296.0), (low, 1.0)].into_iter(),
                    [(divisor as f64, 1.0)].into_iter(),
                )
                .map_err(|_| DigitalEvalError::InvalidClock)?
            };
            Ok(DigitalScalar::Real(units))
        }
        DigitalTimeQuery::Time | DigitalTimeQuery::ShortTime => {
            // Round nonnegative time to the nearest module unit using integer
            // division, including exact half units. No f64 round trip may
            // lose the low bits of $time.
            let remainder = clock.tick % divisor;
            let rounded = clock.tick / divisor + u64::from(remainder >= divisor - remainder);
            Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                query.bit_width().expect("integer time query"),
                rounded,
            )))
        }
    }
}

pub(crate) type ArrayLayouts = HashMap<Vec<(i64, i64)>, crate::array_index::UnpackedArrayLayout>;

pub(crate) fn array_offset<O: DigitalOperands + ?Sized>(
    ops: &O,
    layouts: &mut ArrayLayouts,
    id: ValueId,
    dimensions: &Vec<(i64, i64)>,
    indices: &[(ValueId, bool)],
) -> Result<DigitalScalar, DigitalEvalError> {
    if dimensions.len() != indices.len() {
        return Err(DigitalEvalError::InvalidArrayShape(id));
    }
    // A single bounded coordinate needs no layout construction or lookup.
    if let ([(left, right)], [(index, signed)]) = (dimensions.as_slice(), indices) {
        let low = (*left).min(*right);
        let high = (*left).max(*right);
        let value = match ops.selection_index(*index, *signed)? {
            Some(i) if (low..=high).contains(&i) => FourStateValue::from_u64(64, i.abs_diff(low)),
            _ => FourStateValue::splat(64, FourStateBit::Unknown),
        };
        return Ok(DigitalScalar::FourState(value));
    }
    if !layouts.contains_key(dimensions) {
        let layout = crate::array_index::UnpackedArrayLayout::new(
            dimensions,
            crate::semantic::max_array_elements(),
        )
        .map_err(|_| DigitalEvalError::InvalidArrayShape(id))?;
        layouts.insert(dimensions.clone(), layout);
    }
    let layout = &layouts[dimensions];
    let mut offset = 0usize;
    for (axis, &(index, signed)) in layout.axes().iter().zip(indices) {
        let Some(index) = ops.selection_index(index, signed)? else {
            return Ok(DigitalScalar::FourState(FourStateValue::splat(
                64,
                FourStateBit::Unknown,
            )));
        };
        let Ok(coordinate) = crate::array_index::checked_integer_array_slot(
            index,
            0,
            axis.len(),
            axis.left.min(axis.right),
        ) else {
            return Ok(DigitalScalar::FourState(FourStateValue::splat(
                64,
                FourStateBit::Unknown,
            )));
        };
        offset += coordinate * axis.stride();
    }
    Ok(DigitalScalar::FourState(FourStateValue::from_u64(
        64,
        offset as u64,
    )))
}

pub(crate) fn array_read<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    ops: &O,
    array: super::super::digital::DigitalArrayRef,
    index: ValueId,
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let element = array_element(ops, array, index, signed)?;
    let declaration = declared_signal(plan, array.base)?;
    if declaration.kind.is_real() {
        // IEEE 1364-2005 section 5.2.2 makes an invalid index (outside the
        // bounds, or with an x or z bit) read x, which a real cannot hold, and
        // says no more. Read 0.0, as IEEE 1800-2017 Table 7-1 and Icarus do;
        // a write through such an index changes nothing.
        let value = match element {
            Some(id) => environment
                .read_real_signal(id)
                .ok_or(DigitalEvalError::SignalUnavailable(id))?,
            None => 0.0,
        };
        Ok(DigitalScalar::Real(value))
    } else {
        let value = match element {
            Some(id) => read_signal(environment, declared_signal(plan, id)?)?,
            None if declaration.kind.is_two_state() => FourStateValue::zero(declaration.width),
            None => FourStateValue::splat(declaration.width, FourStateBit::Unknown),
        };
        Ok(DigitalScalar::FourState(value))
    }
}

pub(crate) fn read_real_signal_value<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    signal: DigitalSignalId,
) -> Result<DigitalScalar, DigitalEvalError> {
    // Asked of the plan first, so an id the plan does not declare reports as
    // that rather than as an environment miss.
    declared_signal(plan, signal)?;
    let value = environment
        .read_real_signal(signal)
        .ok_or(DigitalEvalError::SignalUnavailable(signal))?;
    Ok(DigitalScalar::Real(value))
}

/// Verilog-AMS LRM 2.4 section 7.3.3's read of an analog-owned variable.
/// `AnalogProbeUnavailable` asks the executor for a same-time sample barrier.
pub(crate) fn analog_variable<O: DigitalOperands + ?Sized, E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    ops: &O,
    id: ValueId,
    probe: DigitalAnalogProbeId,
    array_index: Option<&super::super::cfg::DigitalAnalogArrayIndex>,
) -> Result<DigitalScalar, DigitalEvalError> {
    use super::super::digital::DigitalAnalogQuantity;
    let probe_id = if let Some(selection) = array_index {
        let selected = match ops.operand(selection.index)? {
            OperandRef::Real(value) => crate::array_index::checked_rounded_i64(value).ok(),
            OperandRef::Integer(value) => Some(i64::from(value)),
            OperandRef::FourState(value) => value.bit_index(selection.signed),
            OperandRef::Effect => return Err(DigitalEvalError::EffectValueRead(selection.index)),
        }
        .ok_or(DigitalEvalError::InvalidNumericConversion {
            value: selection.index,
            detail: "analog array index contains X/Z or is outside the signed 64-bit range",
        })?;
        let offset = i128::from(selected) - i128::from(selection.lower);
        if offset < 0 || offset >= i128::from(selection.len) {
            return Err(DigitalEvalError::InvalidNumericConversion {
                value: selection.index,
                detail: "analog array index is outside the declared bounds",
            });
        }
        let slot = usize::from(probe)
            .checked_add(offset as usize)
            .ok_or(DigitalEvalError::UndeclaredAnalogProbe(probe))?;
        let slot =
            u32::try_from(slot).map_err(|_| DigitalEvalError::UndeclaredAnalogProbe(probe))?;
        DigitalAnalogProbeId::new(slot)
    } else {
        probe
    };
    let declaration = plan
        .analog_probe(probe_id)
        .ok_or(DigitalEvalError::UndeclaredAnalogProbe(probe_id))?;
    let value = environment
        .read_analog_variable(probe_id)
        .ok_or(DigitalEvalError::AnalogProbeUnavailable(probe_id))?;
    if declaration.quantity == DigitalAnalogQuantity::IntegerVariable {
        if !value.is_finite()
            || value.fract() != 0.0
            || value < f64::from(i32::MIN)
            || value > f64::from(i32::MAX)
        {
            return Err(DigitalEvalError::InvalidNumericConversion {
                value: id,
                detail: "an analog integer sample must be a finite signed 32-bit integer",
            });
        }
        Ok(DigitalScalar::FourState(FourStateValue::from_integer(
            32,
            value as i128,
        )))
    } else {
        Ok(DigitalScalar::Real(value))
    }
}

pub(crate) fn analog_flow<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    probe: DigitalAnalogProbeId,
) -> Result<DigitalScalar, DigitalEvalError> {
    if plan.analog_probe(probe).is_none() {
        return Err(DigitalEvalError::UndeclaredAnalogProbe(probe));
    }
    let value = environment
        .read_analog_flow(probe)
        .ok_or(DigitalEvalError::AnalogProbeUnavailable(probe))?;
    Ok(DigitalScalar::Real(value))
}

pub(crate) fn analog_potential<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    probe: DigitalAnalogProbeId,
) -> Result<DigitalScalar, DigitalEvalError> {
    if plan.analog_probe(probe).is_none() {
        return Err(DigitalEvalError::UndeclaredAnalogProbe(probe));
    }
    let value = environment
        .read_analog_potential(probe)
        .ok_or(DigitalEvalError::AnalogProbeUnavailable(probe))?;
    Ok(DigitalScalar::Real(value))
}

pub(crate) fn integer_to_real<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    input: ValueId,
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let value = match ops.operand(input)? {
        // A digital-domain conversion: x and z bits read as 0.
        OperandRef::FourState(value) => value.to_real_unknown_as_zero(signed),
        OperandRef::Integer(value) => Ok(value as f64),
        OperandRef::Real(_) => return Err(DigitalEvalError::MixedValueDomains(input)),
        OperandRef::Effect => return Err(DigitalEvalError::EffectValueRead(input)),
    }
    .map_err(|detail| DigitalEvalError::InvalidNumericConversion { value: id, detail })?;
    Ok(DigitalScalar::Real(value))
}

pub(crate) fn real_to_integer<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    input: ValueId,
    width: u32,
) -> Result<DigitalScalar, DigitalEvalError> {
    let real = ops.real(input)?;
    // An infinity or NaN has no integer: it converts to all `x`, as Icarus
    // converts it, rather than stopping the process.
    if !real.is_finite() {
        return Ok(DigitalScalar::FourState(FourStateValue::splat(
            width,
            FourStateBit::Unknown,
        )));
    }
    let value = FourStateValue::from_real(width, real)
        .map_err(|detail| DigitalEvalError::InvalidNumericConversion { value: id, detail })?;
    Ok(DigitalScalar::FourState(value))
}

pub(crate) fn pure<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    function: &digital_value::DigitalPureFunction,
    args: &[ValueId],
) -> Result<DigitalScalar, DigitalEvalError> {
    match function {
        digital_value::DigitalPureFunction::SignExtend { .. }
        | digital_value::DigitalPureFunction::Replicate { .. } => {
            let [input] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let value = ops.four_state(*input)?;
            function
                .widen(&value)
                .map(DigitalScalar::FourState)
                .ok_or(DigitalEvalError::InvalidSystemCall(id))
        }
        digital_value::DigitalPureFunction::Reduce(op) => {
            let [input] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let value = ops.four_state(*input)?;
            digital_value::reduction(*op, &value)
                .map(DigitalScalar::FourState)
                .ok_or(DigitalEvalError::InvalidSystemCall(id))
        }
        digital_value::DigitalPureFunction::ShortRealArithmetic(op) => {
            let [left, right] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            Ok(DigitalScalar::Real(digital_value::shortreal::arithmetic(
                *op,
                ops.real(*left)?,
                ops.real(*right)?,
            )))
        }
        digital_value::DigitalPureFunction::ShortRealToBits { integer_signed } => {
            let [argument] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let bits = match integer_signed {
                Some(signed) => digital_value::shortreal::from_integer(
                    ops.four_state(*argument)?.as_ref(),
                    *signed,
                ),
                None => digital_value::shortreal::encode(ops.real(*argument)?),
            };
            Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                32,
                u64::from(bits),
            )))
        }
        digital_value::DigitalPureFunction::BitsToShortReal => {
            let [argument] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let pattern = ops.four_state(*argument)?;
            // The input formal is a 32-bit two-state vector.
            let bits = pattern.aval()[0] & !pattern.bval()[0];
            Ok(DigitalScalar::Real(digital_value::shortreal::decode(bits)))
        }
        digital_value::DigitalPureFunction::EnumStep { table, previous } => {
            let [current, steps] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let count = ops
                .four_state(*steps)?
                .to_u64()
                .ok_or(DigitalEvalError::InvalidSystemCall(id))? as u32;
            Ok(DigitalScalar::FourState(table.step(
                ops.four_state(*current)?.as_ref(),
                count,
                *previous,
            )))
        }
        digital_value::DigitalPureFunction::BitQuery(query) => {
            if !query.accepts(args.len()) {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            }
            let input = ops.four_state(args[0])?;
            let mut mask = 0;
            for &control in &args[1..] {
                mask |= digital_value::BitQuery::control(ops.four_state(control)?.bit(0));
            }
            Ok(DigitalScalar::FourState(query.evaluate(&input, mask)))
        }
        digital_value::DigitalPureFunction::Math(math) => {
            if args.len() != math.arity() {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            }
            let mut operands = [0.0f64; 2];
            for (slot, argument) in operands.iter_mut().zip(args) {
                *slot = ops.real(*argument)?;
                if digital_value::real_state(*slot).is_some() {
                    return Ok(DigitalScalar::Real(
                        rspice_veriloga_runtime::real_net::RealSlot::X.to_abi(),
                    ));
                }
            }
            Ok(DigitalScalar::Real(math.apply(&operands[..args.len()])))
        }
        digital_value::DigitalPureFunction::Clog2 => {
            let [argument] = args else {
                return Err(DigitalEvalError::InvalidSystemCall(id));
            };
            let value = ops.four_state(*argument)?;
            Ok(DigitalScalar::FourState(digital_value::clog2(
                value.as_ref(),
            )))
        }
    }
}

pub(crate) fn to_two_state<O: DigitalOperands + ?Sized>(
    ops: &O,
    input: ValueId,
) -> Result<DigitalScalar, DigitalEvalError> {
    let mut bits = ops.four_state(input)?.into_owned();
    bits.coerce_two_state();
    Ok(DigitalScalar::FourState(bits))
}

pub(crate) fn bits_to_real<O: DigitalOperands + ?Sized>(
    ops: &O,
    input: ValueId,
) -> Result<DigitalScalar, DigitalEvalError> {
    let bits = ops.four_state(input)?;
    // `to_u64` refuses a value with an unknown bit, which is exactly the case
    // this node has no answer for. Its `None` is the refusal, reported under
    // this node's own name rather than turned into a number.
    let Some(bits) = bits.resized(64).to_u64() else {
        return Err(DigitalEvalError::UnknownBitsToReal(input));
    };
    Ok(DigitalScalar::Real(f64::from_bits(bits)))
}

pub(crate) fn real_select<O: DigitalOperands + ?Sized>(
    ops: &O,
    condition: ValueId,
    then_value: ValueId,
    else_value: ValueId,
) -> Result<DigitalScalar, DigitalEvalError> {
    let condition = truth(&*ops.four_state(condition)?);
    let then_value = ops.real(then_value)?;
    let else_value = ops.real(else_value)?;
    use rspice_veriloga_runtime::real_net::RealSlot;
    Ok(DigitalScalar::Real(match condition {
        FourStateBit::One => then_value,
        FourStateBit::Zero => else_value,
        FourStateBit::Unknown | FourStateBit::HighImpedance
            if digital_value::real_state(then_value).is_some()
                || digital_value::real_state(else_value).is_some() =>
        {
            if RealSlot::same_value(then_value, else_value) {
                then_value
            } else {
                RealSlot::X.to_abi()
            }
        }
        FourStateBit::Unknown | FourStateBit::HighImpedance => 0.0,
    }))
}

pub(crate) fn bit_select<O: DigitalOperands + ?Sized>(
    ops: &O,
    input: ValueId,
    index: ValueId,
    bounds: (i64, i64),
    signed: bool,
) -> Result<DigitalScalar, DigitalEvalError> {
    let input = ops.four_state(input)?;
    let bit = ops
        .selection_index(index, signed)?
        .map(|index| {
            VectorBounds {
                msb: bounds.0,
                lsb: bounds.1,
            }
            .position_of(index)
        })
        .and_then(|position| u32::try_from(position).ok())
        .filter(|position| *position < input.width())
        .map_or(FourStateBit::Unknown, |position| input.bit(position));
    Ok(DigitalScalar::FourState(FourStateValue::splat(1, bit)))
}

pub(crate) fn packed_update<O: DigitalOperands + ?Sized>(
    ops: &O,
    id: ValueId,
    input: ValueId,
    bounds: (i64, i64),
    select: super::super::digital::DigitalArrayWriteSelect,
    value: ValueId,
) -> Result<DigitalScalar, DigitalEvalError> {
    use super::super::digital::DigitalArrayWriteSelect;
    let mut current = ops.four_state(input)?.into_owned();
    let range = VectorBounds {
        msb: bounds.0,
        lsb: bounds.1,
    };
    if select.origin() != IndexedOrigin::Whole {
        if let Some(slice) = member_slice(ops, select, range)? {
            let value = ops.four_state(value)?;
            let part = clipped_rhs(&value, slice.operand, slice.width);
            patch(&mut current, i64::from(slice.storage), &part);
        }
        return Ok(DigitalScalar::FourState(current));
    }
    let Some(select) = resolve_indexed_select(ops, select, range)? else {
        return Ok(DigitalScalar::FourState(current));
    };
    let select = match select {
        DigitalArrayWriteSelect::Whole => DigitalWriteSelect::Whole,
        DigitalArrayWriteSelect::Bit { index, signed } => {
            let Some(index) = ops
                .selection_index(index, signed)?
                .filter(|index| range.contains(*index))
            else {
                return Ok(DigitalScalar::FourState(current));
            };
            DigitalWriteSelect::Bit(index)
        }
        DigitalArrayWriteSelect::Part { msb, lsb } => DigitalWriteSelect::Part { msb, lsb },
        DigitalArrayWriteSelect::Indexed { .. } => unreachable!("resolved to a part above"),
    };
    let width = select
        .checked_width(range)
        .ok_or(DigitalEvalError::InvalidPackedUpdate(id))?;
    let replacement = ops.four_state(value)?.resized(width);
    patch(&mut current, select.low_position(range), &replacement);
    Ok(DigitalScalar::FourState(current))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn indexed_part_select<O: DigitalOperands + ?Sized>(
    ops: &O,
    input: ValueId,
    base: ValueId,
    signed: bool,
    bounds: (i64, i64),
    width: u32,
    ascending: bool,
    origin: IndexedOrigin,
) -> Result<DigitalScalar, DigitalEvalError> {
    let range = VectorBounds {
        msb: bounds.0,
        lsb: bounds.1,
    };
    let unknown = |bits| FourStateValue::splat(bits, FourStateBit::Unknown);
    if let Some(offset) = origin_offset(ops, origin, range)?
        && let Some(origin_base) = ops.selection_index(base, signed)?
        && let Some(slice) =
            super::super::digital::indexed_slice(range, origin_base, width, ascending, offset)
    {
        let input = ops.four_state(input)?;
        if slice
            .storage
            .checked_add(slice.width)
            .is_none_or(|end| end > input.width())
        {
            return Err(DigitalEvalError::InvalidPackedUpdate(base));
        }
        let part = clipped_rhs(&input, slice.storage, slice.width);
        if slice.width == width {
            return Ok(DigitalScalar::FourState(part));
        }
        // Pad outside the selected row even when the neighboring bits
        // belong to the same packed input. Both planes copy by word.
        let high = width - slice.width - slice.operand;
        Ok(DigitalScalar::FourState(digital_value::concat(&[
            unknown(high),
            part,
            unknown(slice.operand),
        ])))
    } else {
        Ok(DigitalScalar::FourState(unknown(width)))
    }
}

/// A concatenation, gathered into the caller's reused operand buffer.
pub(crate) fn concat<O: DigitalOperands + ?Sized>(
    ops: &O,
    parts: &[ValueId],
    operands: &mut Vec<FourStateValue>,
) -> Result<DigitalScalar, DigitalEvalError> {
    operands.clear();
    let mut failure = None;
    for part in parts {
        match ops.four_state(*part) {
            Ok(value) => operands.push(value.into_owned()),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    let outcome = match failure {
        Some(error) => Err(error),
        None => Ok(DigitalScalar::FourState(digital_value::concat(
            operands.as_slice(),
        ))),
    };
    operands.clear();
    outcome
}

// ============================================================================
// Routine storage
// ============================================================================

/// Apply a frame slot's assignment conversion before publishing to a fork.
#[inline]
pub(crate) fn convert_slot(
    plan: &CanonicalDigitalPlan,
    routine: Option<DigitalRoutineId>,
    slot: u32,
    value: &mut DigitalScalar,
) {
    if let DigitalScalar::FourState(bits) = value
        && routine
            .and_then(|id| plan.routine(id))
            .is_some_and(|r| r.slot_is_two_state(slot))
    {
        bits.coerce_two_state();
    }
}

/// Write a routine variable's storage (IEEE 1364-2005 section 10.2.2): an
/// automatic routine's frame slot, or a static one's signal.
pub(crate) fn store_routine_param<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &mut E,
    slots: &mut [DigitalScalar],
    id: DigitalRoutineId,
    param: &super::super::digital::DigitalRoutineParam,
    value: DigitalScalar,
) -> Result<(), DigitalEvalError> {
    use super::super::digital::DigitalRoutineStorage;
    match (param.storage, value) {
        (DigitalRoutineStorage::Slot(slot), mut value) => match slots.get_mut(slot as usize) {
            Some(stored) => {
                if param.two_state
                    && let DigitalScalar::FourState(bits) = &mut value
                {
                    bits.coerce_two_state();
                }
                *stored = value;
            }
            None => {
                return Err(DigitalEvalError::InvalidRoutineCall {
                    routine: id,
                    detail: "an argument names a slot outside its frame",
                });
            }
        },
        (DigitalRoutineStorage::Signal(signal), DigitalScalar::Real(value)) => {
            environment.write_real_signal(signal, value);
        }
        (DigitalRoutineStorage::Signal(signal), DigitalScalar::FourState(value)) => {
            let declaration = declared_signal(plan, signal)?;
            let width = declaration.width;
            let mut value = if value.width() == width {
                value
            } else {
                value.resized(width)
            };
            if declaration.kind.is_two_state() {
                value.coerce_two_state();
            }
            environment.write_signal(signal, value);
        }
        _ => {
            return Err(DigitalEvalError::InvalidRoutineCall {
                routine: id,
                detail: "an argument value has the wrong domain",
            });
        }
    }
    Ok(())
}

/// Read a routine variable's storage.
pub(crate) fn load_routine_param<E: DigitalEnvironment + ?Sized>(
    plan: &CanonicalDigitalPlan,
    environment: &E,
    slots: &[DigitalScalar],
    id: DigitalRoutineId,
    param: &super::super::digital::DigitalRoutineParam,
) -> Result<DigitalScalar, DigitalEvalError> {
    use super::super::digital::DigitalRoutineStorage;
    match param.storage {
        DigitalRoutineStorage::Slot(slot) => {
            slots
                .get(slot as usize)
                .cloned()
                .ok_or(DigitalEvalError::InvalidRoutineCall {
                    routine: id,
                    detail: "an argument names a slot outside its frame",
                })
        }
        DigitalRoutineStorage::Signal(signal) => {
            let declared = declared_signal(plan, signal)?;
            if declared.kind.is_real() {
                environment
                    .read_real_signal(signal)
                    .map(DigitalScalar::Real)
                    .ok_or(DigitalEvalError::SignalUnavailable(signal))
            } else {
                read_signal(environment, declared).map(DigitalScalar::FourState)
            }
        }
    }
}

// ============================================================================
// Closed real math
// ============================================================================

/// A closed compiler expression's unary real operator.
pub(crate) fn real_unary(op: super::super::cfg::CfgUnaryOp, input: f64) -> f64 {
    super::super::cfg_eval::apply_unary(op, input)
}

/// A closed compiler expression's binary real operator.
pub(crate) fn real_binary(op: super::super::cfg::CfgBinaryOp, left: f64, right: f64) -> f64 {
    super::super::cfg_eval::apply_binary(op, left, right)
}
