//! Static writer checks for SystemVerilog specialized processes. Analyze
//! storage after elaboration so that aliases and cross-root writes name the
//! same cells. The result adds no checks to the event path.

use super::cfg::{CfgFunction, CfgTerminator, CfgValue, CfgValueKind, CfgValueType, DigitalWait};
use super::diagnostic::{CompilerPhase, IrDiagnostic, IrValidationResult, SourceSpanRef};
use super::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalArrayRef, DigitalArrayWriteSelect,
    DigitalProcessKind, DigitalRoutineId, DigitalRoutineStorage, DigitalSensitivityOrigin,
    DigitalSourceLine, DigitalSystemArgument, DigitalWriteSelect, DigitalWriteTarget,
    indexed_part_bounds,
};
use super::digital_value::{self, FourStateValue};
use super::ids::{DigitalProcessId, DigitalSignalId, ValueId};
use crate::semantic::VectorBounds;

/// Inclusive storage positions of the longest static prefix. A dynamic
/// unpacked select covers a contiguous span of *whole* array cells.
#[derive(Clone, Copy, Debug)]
pub(super) struct WritePrefix {
    pub first: DigitalSignalId,
    pub last: DigitalSignalId,
    pub low: u32,
    pub high: u32,
}

impl WritePrefix {
    fn whole(plan: &CanonicalDigitalPlan, signal: DigitalSignalId) -> Option<Self> {
        Self::packed(
            signal,
            plan.signal(signal)?.declared_range(),
            &DigitalWriteSelect::Whole,
        )
    }

    fn array(plan: &CanonicalDigitalPlan, array: DigitalArrayRef) -> Option<Self> {
        let last = DigitalSignalId::new(array.cell_range()?.end - 1);
        Some(Self {
            first: array.base,
            last,
            low: 0,
            high: plan.signal(last)?.width.max(1) - 1,
        })
    }

    fn target(plan: &CanonicalDigitalPlan, target: &DigitalWriteTarget) -> Option<Self> {
        let bounds = plan.signal(target.signal)?.declared_range();
        Self::packed(target.signal, bounds, &target.select)
    }

    fn packed(
        signal: DigitalSignalId,
        bounds: VectorBounds,
        select: &DigitalWriteSelect,
    ) -> Option<Self> {
        let start = select.low_position(bounds);
        let end = start.saturating_add(i64::from(select.checked_width(bounds)?));
        let low = start.max(0);
        let limit = end.min(i64::from(bounds.width()));
        (low < limit).then_some(Self {
            first: signal,
            last: signal,
            low: low as u32,
            high: (limit - 1) as u32,
        })
    }
}

/// Reuse the evaluator's operations for sized index arithmetic. Never run
/// arbitrary expressions, chase a cyclic graph, or allocate to an unchecked
/// width while inspecting an artifact.
fn constant_bits(values: &[CfgValue], id: ValueId, budget: &mut usize) -> Option<FourStateValue> {
    use CfgValueKind::*;
    *budget = budget.checked_sub(1)?;
    let node = values.get(usize::from(id))?;
    let width = match node.value_type {
        CfgValueType::Integer => 32,
        CfgValueType::FourState {
            width: width @ 1..=crate::semantic::MAX_DIGITAL_VECTOR_WIDTH,
        } => width,
        _ => return None,
    };
    let remaining = *budget;
    let mut bits = |id| constant_bits(values, id, budget);
    let value = match &node.kind {
        FourStateConstant(v) => v.clone(),
        IntegerConstant(v) => FourStateValue::from_integer(32, i128::from(*v)),
        DigitalArithmetic {
            op,
            left,
            right,
            signed,
        } => digital_value::arithmetic(*op, &bits(*left)?, &bits(*right)?, *signed),
        DigitalBitwise { op, left, right } => {
            digital_value::bitwise(*op, &bits(*left)?, &bits(*right)?)
        }
        DigitalBitwiseNot { input } => digital_value::bitwise_not(&bits(*input)?),
        DigitalToTwoState { input } => {
            let mut value = bits(*input)?;
            value.coerce_two_state();
            value
        }
        DigitalLogicalNot { input } => digital_value::logical_not(&bits(*input)?),
        DigitalEquality {
            left,
            right,
            negate,
            signed,
        } => digital_value::equality(&bits(*left)?, &bits(*right)?, *negate, *signed),
        DigitalShift { op, value, count } => {
            digital_value::shift(*op, &bits(*value)?, &bits(*count)?)
        }
        DigitalPartSelect {
            input, msb, lsb, ..
        } if msb.abs_diff(*lsb) == u64::from(width - 1) => {
            digital_value::part_select(&bits(*input)?, *msb, *lsb)
        }
        DigitalPure {
            function:
                function @ (digital_value::DigitalPureFunction::SignExtend { .. }
                | digital_value::DigitalPureFunction::Replicate { .. }),
            args,
        } => {
            let [input] = args.as_slice() else {
                return None;
            };
            function.widen(&bits(*input)?)?
        }
        DigitalPure {
            function: digital_value::DigitalPureFunction::Reduce(op),
            args,
        } => {
            let [input] = args.as_slice() else {
                return None;
            };
            digital_value::reduction(*op, &bits(*input)?)?
        }
        DigitalConcat { parts } if parts.len() <= width as usize => {
            // All the repeated sign bits use one SSA projection. Charge it
            // once, and limit the scan to one inline word or the old budget.
            if let Some((source, fill)) = parts.split_last()
                && let Some(sign) = fill.first()
                && let Some(DigitalPartSelect {
                    input,
                    msb,
                    lsb,
                    resize: true,
                }) = values.get(usize::from(*sign)).map(|v| &v.kind)
                && source == input
                && msb == lsb
                && fill.len() <= remaining.max(digital_value::INLINE_VALUE_BITS as usize)
                && fill.iter().all(|id| id == sign)
            {
                *budget = budget.checked_sub(1)?;
                let source = constant_bits(values, *source, budget)?;
                return (i64::from(source.width()) - 1 == *msb
                    && source.width() as usize + fill.len() == width as usize)
                    .then(|| source.extended(width, true));
            }
            let parts = parts
                .iter()
                .map(|id| bits(*id))
                .collect::<Option<Vec<_>>>()?;
            if parts.iter().map(|v| u64::from(v.width())).sum::<u64>() != u64::from(width) {
                return None;
            }
            digital_value::concat(&parts)
        }
        _ => return None,
    };
    (value.width() == width).then_some(value)
}

/// IEEE 1800-2017 11.5.1–3. A constant X/Z or unrepresentable selector
/// cannot name any storage. A runtime selector retains the preceding prefix.
pub(super) enum Coordinate {
    Dynamic,
    Known(i64),
    Invalid,
}

fn coordinate(values: &[CfgValue], id: ValueId, signed: bool) -> Coordinate {
    let Some(node) = values.get(usize::from(id)) else {
        return Coordinate::Dynamic;
    };
    let index = match &node.kind {
        CfgValueKind::FourStateConstant(value)
            if value.width() > 0
                && value.width() <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                && node.value_type
                    == (CfgValueType::FourState {
                        width: value.width(),
                    }) =>
        {
            value.bit_index(signed)
        }
        CfgValueKind::IntegerConstant(value) => Some(i64::from(*value)),
        CfgValueKind::RealConstant(value) => crate::array_index::checked_rounded_i64(*value).ok(),
        _ => {
            let Some(bits) = constant_bits(values, id, &mut 128) else {
                return Coordinate::Dynamic;
            };
            bits.bit_index(signed)
        }
    };
    index.map_or(Coordinate::Invalid, Coordinate::Known)
}

/// Flat start and remaining span of a multidimensional static prefix.
/// For a[i][j], a constant i and variable j claim just row i.
fn array_offset(
    values: &[CfgValue],
    dimensions: &[(i64, i64)],
    indices: &[(ValueId, bool)],
) -> Option<(i64, Option<u32>)> {
    use crate::array_index::{UnpackedArrayLayout, checked_integer_array_slot};
    if dimensions.len() != indices.len() {
        return None;
    }
    let layout =
        UnpackedArrayLayout::new(dimensions, crate::semantic::max_array_elements()).ok()?;
    let mut offset = 0;
    for (axis, &(index, signed)) in layout.axes().iter().zip(indices) {
        let index = match coordinate(values, index, signed) {
            Coordinate::Known(index) => index,
            Coordinate::Invalid => return None,
            Coordinate::Dynamic => {
                return Some((
                    offset as i64,
                    Some(u32::try_from(axis.len() * axis.stride()).ok()?),
                ));
            }
        };
        offset += checked_integer_array_slot(index, 0, axis.len(), axis.left.min(axis.right))
            .ok()?
            * axis.stride();
    }
    Some((offset as i64, None))
}

pub(super) fn packed_index(function: &CfgFunction, index: ValueId, signed: bool) -> Coordinate {
    use super::digital_value::ArithmeticOp;
    use CfgValueKind::{DigitalArithmetic, DigitalArrayOffset, FourStateConstant};
    let displacement = |id: ValueId| {
        function
            .values
            .get(usize::from(id))
            .filter(|v| v.value_type == (CfgValueType::FourState { width: 64 }))
            .map(|v| &v.kind)
    };
    let constant = |id| matches!(displacement(id), Some(FourStateConstant(_)));
    // parser::generate::packed removes fixed axes, then sums normalized
    // displacements in declaration order. The first remaining axis decides
    // whether any storage is named. Later indices can still have side effects.
    // Sums are balanced. Bound the walk even for a cyclic artifact.
    let mut axis = index;
    for _ in 0..64 {
        match displacement(axis) {
            Some(DigitalArrayOffset {
                dimensions,
                indices,
            }) => {
                return match array_offset(&function.values, dimensions, indices) {
                    Some((offset, None)) if axis == index => Coordinate::Known(offset),
                    Some(_) => Coordinate::Dynamic,
                    None => Coordinate::Invalid,
                };
            }
            Some(DigitalArithmetic {
                op,
                left,
                right,
                signed: false,
            }) => {
                axis = match op {
                    ArithmeticOp::Add => *left,
                    ArithmeticOp::Mul if constant(*right) => *left,
                    ArithmeticOp::Sub if constant(*left) => *right,
                    _ => break,
                };
            }
            _ => break,
        }
    }
    coordinate(&function.values, index, signed)
}

/// Resolve whole cells before any packed select. Keep a dynamic coordinate
/// dynamic even on a one-element axis, where it can still be out of range.
pub(super) fn array_prefix(
    values: &[CfgValue],
    array: DigitalArrayRef,
    index: ValueId,
    signed: bool,
) -> Option<(DigitalSignalId, u32, bool)> {
    let node = values.get(usize::from(index))?;
    let (index, dynamic) = if let CfgValueKind::DigitalArrayOffset {
        dimensions,
        indices,
    } = &node.kind
    {
        if node.value_type != (CfgValueType::FourState { width: 64 }) {
            return None;
        }
        array_offset(values, dimensions, indices)?
    } else {
        match coordinate(values, index, signed) {
            Coordinate::Known(index) => (index, None),
            Coordinate::Invalid => return None,
            Coordinate::Dynamic => (array.lower, Some(array.len)),
        }
    };
    let first = array.element(index)?;
    let len = dynamic.unwrap_or(1);
    (first.index().checked_add(len)? <= array.cell_range()?.end).then_some((
        first,
        len,
        dynamic.is_some(),
    ))
}

/// Static routine locals use synthetic signals. A hierarchically visible
/// item keeps its separately declared, addressable storage instead.
pub(super) fn routine_private(plan: &CanonicalDigitalPlan, signal: DigitalSignalId) -> bool {
    plan.signal(signal)
        .is_some_and(|s| s.synthetic && s.local.is_none())
}

pub(super) fn write_prefix(
    plan: &CanonicalDigitalPlan,
    function: &CfgFunction,
    kind: &CfgValueKind,
) -> Option<WritePrefix> {
    use CfgValueKind::*;
    let (signal, &(msb, lsb), &select) = match kind {
        DigitalBlockingWrite { target, .. }
        | DigitalNonblockingWrite { target, .. }
        | DigitalDriverWrite { target, .. } => return WritePrefix::target(plan, target),
        DigitalSystemTask { site, .. } | DigitalSystemFunction { site, .. } => {
            // Memory arguments are written directly by $readmem* or
            // $fread. Scalar call outputs have ordinary write nodes.
            return plan
                .system_calls
                .get(site.index())?
                .arguments
                .iter()
                .find_map(|arg| {
                    if let DigitalSystemArgument::Array { array, .. } = arg {
                        WritePrefix::array(plan, *array)
                    } else {
                        None
                    }
                });
        }
        DigitalPackedBlockingWrite {
            signal,
            bounds,
            select,
            ..
        }
        | DigitalPackedNonblockingWrite {
            signal,
            bounds,
            select,
            ..
        } => (*signal, bounds, select),
        DigitalArrayBlockingWrite {
            array,
            bounds,
            index,
            signed,
            select,
            ..
        }
        | DigitalArrayNonblockingWrite {
            array,
            bounds,
            index,
            signed,
            select,
            ..
        } => {
            let (base, len, dynamic) = array_prefix(&function.values, *array, *index, *signed)?;
            if dynamic {
                return WritePrefix::array(
                    plan,
                    DigitalArrayRef {
                        base,
                        lower: 0,
                        len,
                    },
                );
            }
            (base, bounds, select)
        }
        _ => return None,
    };
    let bounds = VectorBounds { msb, lsb };
    let select = match select {
        DigitalArrayWriteSelect::Whole => DigitalWriteSelect::Whole,
        DigitalArrayWriteSelect::Part { msb, lsb } => DigitalWriteSelect::Part { msb, lsb },
        DigitalArrayWriteSelect::Bit { index, signed } => {
            match packed_index(function, index, signed) {
                Coordinate::Known(index) => DigitalWriteSelect::Bit(index),
                Coordinate::Invalid => return None,
                Coordinate::Dynamic => DigitalWriteSelect::Whole,
            }
        }
        DigitalArrayWriteSelect::Indexed {
            base,
            signed,
            width,
            ascending,
            origin,
        } => {
            if origin
                .operand()
                .is_some_and(|id| matches!(packed_index(function, id, false), Coordinate::Invalid))
            {
                return None;
            }
            if let super::digital::IndexedOrigin::Field {
                offset,
                width,
                stride: 0,
                ..
            } = origin
            {
                return Some(WritePrefix {
                    first: signal,
                    last: signal,
                    low: offset,
                    high: offset.checked_add(width.checked_sub(1)?)?,
                });
            }
            if let super::digital::IndexedOrigin::Dynamic(_)
            | super::digital::IndexedOrigin::Field { .. } = origin
            {
                return WritePrefix::packed(
                    signal,
                    plan.signal(signal)?.declared_range(),
                    &DigitalWriteSelect::Whole,
                );
            }
            let base = match packed_index(function, base, signed) {
                Coordinate::Known(base) => Some(base),
                Coordinate::Invalid => return None,
                Coordinate::Dynamic => None,
            };
            if let super::digital::IndexedOrigin::Fixed(offset) = origin {
                let (low, size) = if let Some(base) = base {
                    let slice =
                        super::digital::indexed_slice(bounds, base, width, ascending, offset)?;
                    (slice.storage, slice.width)
                } else {
                    (offset, bounds.width())
                };
                return Some(WritePrefix {
                    first: signal,
                    last: signal,
                    low,
                    high: low.checked_add(size - 1)?,
                });
            }
            if let Some(base) = base {
                let (msb, lsb) = indexed_part_bounds(bounds, base, width, ascending)?;
                DigitalWriteSelect::Part { msb, lsb }
            } else {
                DigitalWriteSelect::Whole
            }
        }
    };
    WritePrefix::packed(signal, bounds, &select)
}

/// Memory loading is a host effect. A specialized-out load, e.g.
/// `if (INIT_F != 0) $readmemh(...)`, has no effect on storage. This
/// exception never removes a syntactic assignment from ownership checks.
/// Unknown conditions keep both paths. Compute once, lazily, only for
/// functions that have a system call with a whole-memory output.
fn reachable_instructions(function: &CfgFunction) -> Vec<bool> {
    let mut reached = vec![false; function.values.len()];
    let mut visited = vec![false; function.blocks.len()];
    let mut pending = vec![function.entry];
    while let Some(id) = pending.pop() {
        let index = usize::from(id);
        let Some(block) = function.blocks.get(index) else {
            continue;
        };
        if std::mem::replace(&mut visited[index], true) {
            continue;
        }
        for instruction in &block.instructions {
            if let Some(slot) = reached.get_mut(usize::from(instruction.result)) {
                *slot = true;
            }
        }
        match &block.terminator {
            CfgTerminator::Branch {
                condition,
                then_target,
                else_target,
                ..
            } => {
                let known =
                    constant_bits(&function.values, *condition, &mut 128).and_then(|v| v.to_u64());
                if known != Some(0) {
                    pending.push(*then_target);
                }
                if known != Some(1) {
                    pending.push(*else_target);
                }
            }
            CfgTerminator::Jump { target, .. } => pending.push(*target),
            CfgTerminator::Wait { wait, resume, .. } => {
                pending.push(*resume);
                if let DigitalWait::Fork { branches } = wait {
                    pending.extend(branches);
                }
            }
            CfgTerminator::Return | CfgTerminator::Unset => {}
        }
    }
    reached
}

#[derive(Clone, Copy)]
struct Writer<'a> {
    exclusive: Option<DigitalProcessId>,
    continuous: Option<DigitalProcessId>,
    initializer: bool,
    name: &'static str,
    span: SourceSpanRef,
    origin: Option<&'a DigitalSourceLine>,
}

impl<'a> Writer<'a> {
    fn ordinary(name: &'static str, span: SourceSpanRef) -> Self {
        Self {
            exclusive: None,
            continuous: None,
            initializer: false,
            name,
            span,
            origin: None,
        }
    }

    fn process(process: &'a CfgDigitalProcess) -> Self {
        let (name, exclusive) = match process.static_sensitivity.as_ref().map(|s| s.origin) {
            Some(DigitalSensitivityOrigin::AlwaysFf) => ("always_ff", Some(process.id)),
            Some(DigitalSensitivityOrigin::AlwaysComb) => ("always_comb", Some(process.id)),
            Some(DigitalSensitivityOrigin::AlwaysLatch) => ("always_latch", Some(process.id)),
            _ => (process.kind.keyword(), None),
        };
        Self {
            exclusive,
            initializer: process.kind == DigitalProcessKind::StaticInitializer,
            continuous: (process.kind == DigitalProcessKind::ContinuousAssign)
                .then_some(process.id),
            name,
            span: process.span,
            origin: process.origin.as_ref(),
        }
    }

    fn describe(self) -> String {
        match self.origin {
            Some(at) => format!("`{}` at {}:{}", self.name, at.file, at.line),
            None => format!("`{}`", self.name),
        }
    }

    fn error(self, problem: &str) -> Vec<IrDiagnostic> {
        vec![IrDiagnostic::error(
            CompilerPhase::Scheduling,
            format!("`{}` {problem}", self.name),
            self.span,
        )]
    }
}

#[derive(Default)]
struct Visits {
    ordinary: bool,
    specialized: [[Option<DigitalProcessId>; 2]; 2],
}

impl Visits {
    // The same resolved body always has the same write prefixes. Two
    // distinct specialized callers already conflict on every nonprivate
    // write. Keep a pair per timing policy (only FF permits a delayed NBA),
    // bounding the walk even for recursive and heavily shared helpers.
    fn enter(&mut self, process: Option<DigitalProcessId>, ff: bool) -> bool {
        let Some(id) = process else {
            return !std::mem::replace(&mut self.ordinary, true);
        };
        let owners = &mut self.specialized[usize::from(ff)];
        if owners.contains(&Some(id)) || owners[1].is_some() {
            return false;
        }
        let slot = usize::from(owners[0].is_some());
        owners[slot] = Some(id);
        true
    }
}

struct Writers<'a> {
    plan: &'a CanonicalDigitalPlan,
    claims: Vec<(WritePrefix, Writer<'a>)>,
    visits: Vec<Visits>,
    pending: Vec<DigitalRoutineId>,
    initialized: std::collections::HashSet<DigitalSignalId>,
}

impl<'a> Writers<'a> {
    fn claim(&mut self, prefix: Option<WritePrefix>, writer: Writer<'a>) {
        if let Some(prefix) = prefix {
            self.claims.push((prefix, writer));
        }
    }

    // A function writing a global inherits its caller's ownership.
    fn walk(&mut self, writer: Writer<'a>, root: &CfgFunction) -> IrValidationResult {
        self.scan(writer, root, false)?;
        let ff = writer
            .exclusive
            .and_then(|id| self.plan.process(id))
            .and_then(|p| p.static_sensitivity.as_ref())
            .is_some_and(|s| s.origin == DigitalSensitivityOrigin::AlwaysFf);
        while let Some(id) = self.pending.pop() {
            let Some(routine) = self.plan.routines.get(id.index()) else {
                return Err(writer.error("calls an unknown routine"));
            };
            if !self.visits[id.index()].enter(writer.exclusive, ff) {
                continue;
            }
            for param in &routine.params {
                if param.is_input()
                    && let DigitalRoutineStorage::Signal(signal) = param.storage
                    && !routine_private(self.plan, signal)
                {
                    self.claim(WritePrefix::whole(self.plan, signal), writer);
                }
            }
            self.scan(writer, &routine.function, true)?;
        }
        Ok(())
    }

    fn scan(
        &mut self,
        writer: Writer<'a>,
        root: &CfgFunction,
        routine: bool,
    ) -> IrValidationResult {
        let specialized = writer.exclusive.and_then(|id| self.plan.process(id));
        let control = specialized.and_then(|p| p.static_sensitivity.as_ref());
        let ff = control.is_some_and(|s| s.origin == DigitalSensitivityOrigin::AlwaysFf);
        let mut event = false;
        for function in super::digital_validate::process_functions(root) {
            let mut live = None;
            for node in &function.values {
                use CfgValueKind::*;
                match &node.kind {
                    DigitalCall { routine, .. } => self.pending.push(*routine),
                    DigitalOverride { .. } if specialized.is_some() => {
                        return Err(writer.error("cannot install or remove a procedural override"));
                    }
                    DigitalNonblockingWrite {
                        wait: Some(wait), ..
                    }
                    | DigitalPackedNonblockingWrite {
                        wait: Some(wait), ..
                    }
                    | DigitalArrayNonblockingWrite {
                        wait: Some(wait), ..
                    } if specialized.is_some()
                        && !(matches!(wait.as_ref(), DigitalWait::Delay(_)) && ff) =>
                    {
                        return Err(
                            writer.error("cannot use another timing control on an assignment")
                        );
                    }
                    _ => {}
                }
                if let Some(prefix) = write_prefix(self.plan, function, &node.kind)
                    && !(routine && routine_private(self.plan, prefix.first))
                {
                    if matches!(
                        node.kind,
                        DigitalSystemTask { .. } | DigitalSystemFunction { .. }
                    ) && live
                        .get_or_insert_with(|| reachable_instructions(function))
                        .get(usize::from(node.id))
                        == Some(&false)
                    {
                        continue;
                    }
                    // Static assignments precede the first procedural write.
                    // A continuous driver conflicts with either kind of
                    // initializer, including a single element of an array.
                    if writer.initializer
                        && !routine
                        && matches!(
                            node.kind,
                            DigitalBlockingWrite { .. } | DigitalArrayBlockingWrite { .. }
                        )
                    {
                        self.initialized.insert(prefix.first);
                        continue;
                    }
                    let mut owner = writer;
                    if !routine
                        && let Some(id) = writer.continuous
                        && matches!(node.kind, DigitalBlockingWrite { .. })
                    {
                        // An SV variable can have one continuous assignment
                        // (including a port copy), never both that driver
                        // and a declaration initializer. The other members
                        // of the same concatenation can be resolved nets.
                        if let Some(signal) = self.plan.signal(prefix.first)
                            && (signal.initial_value.is_some()
                                || self.initialized.contains(&prefix.first))
                        {
                            self.claim(Some(prefix), Writer::ordinary("initializer", signal.span));
                        }
                        owner.exclusive = Some(id);
                    }
                    self.claims.push((prefix, owner));
                }
            }
            for block in &function.blocks {
                let CfgTerminator::Wait { wait, .. } = &block.terminator else {
                    continue;
                };
                if let DigitalWait::Call { routine, .. } = wait {
                    self.pending.push(*routine);
                    continue;
                }
                let Some(control) = control else {
                    continue;
                };
                if matches!(wait, DigitalWait::Disable { .. } | DigitalWait::Startup) {
                    continue;
                }
                if routine
                    || event
                    || !std::ptr::eq(function, root)
                    || !matches!(wait, DigitalWait::Event(terms) if *terms == control.terms)
                {
                    return Err(writer.error(
                        "cannot contain blocking timing controls or fork/join in its body",
                    ));
                }
                event = true;
            }
        }
        if let (Some(process), Some(control)) = (specialized, control)
            && !routine
        {
            if process.kind != DigitalProcessKind::Always
                || !event
                || (ff
                    && (control.terms.is_empty()
                        || control.terms.iter().any(|term| term.edge.is_none())))
            {
                return Err(writer.error("requires a single matching static event control"));
            }
        }
        Ok(())
    }

    // In start order the farthest-reaching earlier interval suffices.
    // Any overlapping unlike owners involving a specialized process
    // would already have failed. Dynamic memories cost one interval.
    fn check(mut self) -> IrValidationResult {
        self.claims.sort_by_key(|(p, _)| (p.first, p.low));
        let mut active: Option<((DigitalSignalId, u32), Writer<'_>)> = None;
        let read_only: std::collections::BTreeSet<_> = self
            .plan
            .clocking
            .iter()
            .flat_map(|block| block.read_only())
            .collect();
        for (prefix, writer) in self.claims {
            if !read_only.is_empty() && read_only.range(prefix.first..=prefix.last).next().is_some()
            {
                return Err(
                    writer.error("cannot write a clocking input or trigger its clocking block")
                );
            }
            if let Some((end, other)) = active
                && (prefix.first, prefix.low) <= end
            {
                if writer.exclusive != other.exclusive {
                    let Some(signal) = self.plan.signal(prefix.first) else {
                        return Err(writer.error("writes undeclared storage"));
                    };
                    let message = format!(
                        "conflicting writers of `{}`: {} and {} write overlapping storage",
                        signal.name,
                        other.describe(),
                        writer.describe()
                    );
                    return Err([other, writer]
                        .into_iter()
                        .map(|w| IrDiagnostic::error(CompilerPhase::Scheduling, &message, w.span))
                        .collect());
                }
                if end >= (prefix.last, prefix.high) {
                    continue;
                }
            }
            active = Some(((prefix.last, prefix.high), writer));
        }
        Ok(())
    }
}

pub(super) fn validate(plan: &CanonicalDigitalPlan) -> IrValidationResult {
    if plan.clocking.is_empty()
        && !plan.processes.iter().any(|p| {
            Writer::process(p).exclusive.is_some()
                || (p.kind == DigitalProcessKind::ContinuousAssign
                    && p.function
                        .values
                        .iter()
                        .any(|n| matches!(n.kind, CfgValueKind::DigitalBlockingWrite { .. })))
        })
    {
        return Ok(());
    }
    let mut writers = Writers {
        plan,
        claims: Vec::new(),
        pending: Vec::new(),
        initialized: Default::default(),
        visits: (0..plan.routines.len())
            .map(|_| Visits::default())
            .collect(),
    };
    // Static declaration initialization precedes all procedures (1800
    // section 6.8). Only an explicit initial block is a competing process.
    for process in plan
        .processes
        .iter()
        .filter(|p| p.kind == DigitalProcessKind::StaticInitializer)
    {
        writers.walk(Writer::process(process), &process.function)?;
    }
    for process in plan
        .processes
        .iter()
        .filter(|p| p.kind != DigitalProcessKind::StaticInitializer)
    {
        writers.walk(Writer::process(process), &process.function)?;
    }
    for output in plan.clocking.iter().flat_map(|block| &block.outputs) {
        if let Some(proxy) = plan.signal(output.storage) {
            writers.claim(
                WritePrefix::whole(plan, output.target),
                Writer::ordinary("clocking output", proxy.span),
            );
        }
    }
    for property in &plan.properties {
        if let super::digital_properties::PropertyFailure::Assign(id, _) = property.failure {
            writers.claim(
                WritePrefix::whole(plan, id),
                Writer::ordinary("assertion action", property.span),
            );
        }
    }
    for check in &plan.delays.checks {
        if let Some(signal) = check.notifier {
            writers.claim(
                WritePrefix::whole(plan, signal),
                Writer::ordinary("timing notifier", check.span),
            );
        }
    }
    for site in &plan.overrides {
        let writer = Writer::ordinary(site.kind.keyword(), site.span);
        for target in &site.targets {
            writers.claim(WritePrefix::target(plan, &target.target), writer);
        }
        if let Some(value) = &site.value {
            writers.walk(writer, &value.evaluator.function)?;
        }
    }
    for observer in &plan.observers {
        if let Some(site) = plan.system_calls.get(observer.site.index()) {
            writers.walk(Writer::ordinary("observer", site.span), &observer.function)?;
        }
    }
    for evaluator in plan.delays.expressions.iter().map(|e| &e.evaluator).chain(
        plan.analog_event_expressions
            .iter()
            .map(|e| &e.value.evaluator),
    ) {
        writers.walk(
            Writer::ordinary("evaluator", evaluator.span),
            &evaluator.function,
        )?;
    }
    writers.check()
}
