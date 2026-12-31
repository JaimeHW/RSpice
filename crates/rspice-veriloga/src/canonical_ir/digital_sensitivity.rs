//! IEEE 1800-2017 section 9.2.2.2.1. Resolve the implicit event after binding
//! calls and storage, when two names for a signal have one identity.
//! Legacy @* retains its lexical read set and its wait before the body.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::cfg::{CfgFunction, CfgTerminator, CfgValueKind as Kind, DigitalWait};
use super::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalProcessKind, DigitalRoutineId,
    DigitalSensitivityOrigin as Origin, DigitalSensitivityTerm as Term, indexed_slice,
};
use super::digital_ownership::{
    Coordinate, array_prefix, packed_index, routine_private, write_prefix,
};
use super::ids::{BlockId, DigitalSignalId as Signal, ValueId};
use crate::semantic::VectorBounds;

fn implicit(process: &CfgDigitalProcess) -> bool {
    process
        .static_sensitivity
        .as_ref()
        .is_some_and(|sensitivity| {
            matches!(sensitivity.origin, Origin::AlwaysComb | Origin::AlwaysLatch)
        })
}

// A process may call a function of another top-level module. Sealing the
// linked plan must replace the provisional read set of the stand-in.
pub(super) fn populate(plan: &mut CanonicalDigitalPlan) -> Result<(), String> {
    for index in 0..plan.processes.len() {
        let process = &plan.processes[index];
        if !implicit(process) {
            continue;
        }
        let (block, terms) = subscription(plan, process)?;
        let process = &mut plan.processes[index];
        let CfgTerminator::Wait {
            wait: DigitalWait::Event(wait),
            ..
        } = &mut process.function.blocks[block].terminator
        else {
            unreachable!()
        };
        wait.clone_from(&terms);
        process.static_sensitivity.as_mut().unwrap().terms = terms;
    }
    Ok(())
}

// Validation of a decoded plan checks both copies. It must never silently
// repair a missing wake-up or a forged subscription.
pub(super) fn validate(plan: &CanonicalDigitalPlan) -> Result<(), String> {
    for process in plan.processes.iter().filter(|p| implicit(p)) {
        let (block, expected) = subscription(plan, process)?;
        let CfgTerminator::Wait {
            wait: DigitalWait::Event(wait),
            ..
        } = &process.function.blocks[block].terminator
        else {
            unreachable!()
        };
        if *wait != expected || process.static_sensitivity.as_ref().unwrap().terms != expected {
            return Err(format!(
                "incorrect implicit sensitivity on process {}",
                process.id
            ));
        }
    }
    Ok(())
}

fn subscription(
    plan: &CanonicalDigitalPlan,
    process: &CfgDigitalProcess,
) -> Result<(usize, Vec<Term>), String> {
    let mut waits = process
        .function
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| match block.terminator {
            CfgTerminator::Wait {
                wait: DigitalWait::Event(_),
                resume,
                ..
            } => Some((index, resume)),
            _ => None,
        });
    let Some((wait, resume)) = waits.next() else {
        return Err("implicit process has no end-of-body wait".into());
    };
    if process.kind != DigitalProcessKind::Always || waits.next().is_some() {
        return Err("implicit process needs exactly one end-of-body wait".into());
    }

    let mut access = Access::default();
    access.visit(plan, process, &process.function, Some(resume))?;
    let mut seen = BTreeSet::new();
    while let Some(id) = access.functions.pop() {
        if !seen.insert(id) {
            continue;
        }
        let routine = plan
            .routines
            .get(id.index())
            .ok_or("invalid function in implicit process")?;
        // Task enables are separate suspension sites. Their actual arguments
        // are read in the caller, but their bodies add no implicit triggers.
        access.visit(plan, process, &routine.function, None)?;
    }
    Ok((wait, access.terms(plan)))
}

#[derive(Default)]
struct Access {
    functions: Vec<DigitalRoutineId>,
    by_signal: BTreeMap<Signal, Accesses>,
    arrays: BTreeSet<(u32, u32)>,
    written_arrays: Vec<Interval>,
}

// Half-open storage positions. Intervals keep the cost independent of
// packed width, including a read of a 131072-bit vector.
type Interval = (u32, u32);
#[derive(Default)]
struct Accesses {
    reads: Vec<Interval>,
    writes: Vec<Interval>,
}

impl Access {
    fn visit(
        &mut self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        root: &CfgFunction,
        resume: Option<BlockId>,
    ) -> Result<(), String> {
        // IEEE 1800-2017 6.21, 10.5. A static initializer may span several
        // blocks (?:, &&, ||). Mark the recurring body first, following both
        // arms even for known conditions. Only blocks unique to startup are
        // excluded. Functions execute from their entry on every call.
        let routine = resume.is_none();
        let mut startup = Vec::new();
        if let Some(body) = resume.filter(|id| *id != root.entry) {
            startup.resize(root.blocks.len(), None);
            let mut pending = Vec::new();
            for (entry, once) in [(body, false), (root.entry, true)] {
                pending.push(entry);
                while let Some(id) = pending.pop() {
                    let mark = startup
                        .get_mut(usize::from(id))
                        .ok_or("implicit process has an invalid control-flow target")?;
                    if mark.is_none() {
                        *mark = Some(once);
                        pending.extend(root.block(id).successors());
                    }
                }
            }
        }
        for (index, function) in super::digital_validate::process_functions(root).enumerate() {
            let projections = projections(function);
            let instructions = function
                .blocks
                .iter()
                .filter(|b| index != 0 || startup.get(usize::from(b.id)) != Some(&Some(true)))
                .flat_map(|b| &b.instructions);
            for instruction in instructions {
                let value = function.value(instruction.result);
                if let Some(target) = write_prefix(plan, function, &value.kind) {
                    // A dynamic unpacked index claims entire cells. Keep
                    // these as intervals even for a very large memory.
                    if target.first != target.last {
                        self.written_arrays
                            .push((target.first.index(), target.last.index() + 1));
                    } else {
                        self.by_signal
                            .entry(target.first)
                            .or_default()
                            .writes
                            .push((target.low, target.high + 1));
                    }
                }
                let id = match value.kind {
                    Kind::DigitalCall { routine, .. } => {
                        self.functions.push(routine);
                        continue;
                    }
                    Kind::DigitalSignalRead { signal } | Kind::DigitalRealSignalRead { signal } => {
                        signal
                    }
                    Kind::DigitalArrayRead {
                        array,
                        index,
                        signed,
                    } => {
                        let Some((first, count, dynamic)) =
                            array_prefix(&function.values, array, index, signed)
                        else {
                            continue;
                        };
                        if dynamic {
                            let range = first.index()..first.index() + count;
                            if self.arrays.insert((range.start, range.end)) {
                                for id in range {
                                    self.read(plan, process, Signal::new(id), routine, None)?;
                                }
                            }
                            continue;
                        }
                        first
                    }
                    _ => continue,
                };
                self.read(plan, process, id, routine, projections.get(&value.id))?;
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        plan: &CanonicalDigitalPlan,
        process: &CfgDigitalProcess,
        id: Signal,
        routine: bool,
        projection: Option<&std::ops::Range<i64>>,
    ) -> Result<(), String> {
        let signal = plan.signal(id).ok_or("undeclared implicit event signal")?;
        if signal
            .local
            .as_ref()
            .is_some_and(|local| local.process == process.id)
            || (routine && routine_private(plan, id))
        {
            return Ok(());
        }
        let width = signal.width.max(1);
        let (start, end) = match projection {
            None => (0, width),
            Some(range) => {
                let limit = i64::from(width);
                (
                    range.start.clamp(0, limit) as u32,
                    range.end.clamp(0, limit) as u32,
                )
            }
        };
        if start < end {
            self.by_signal
                .entry(id)
                .or_default()
                .reads
                .push((start, end));
        }
        Ok(())
    }

    fn terms(mut self, plan: &CanonicalDigitalPlan) -> Vec<Term> {
        let mut out = Vec::new();
        merge(&mut self.written_arrays);
        let mut arrays = self.written_arrays.into_iter().peekable();
        for (signal, mut access) in self.by_signal {
            if access.reads.is_empty() {
                continue;
            }
            while arrays.peek().is_some_and(|&(_, hi)| hi <= signal.index()) {
                arrays.next();
            }
            if arrays.peek().is_some_and(|&(lo, _)| lo <= signal.index()) {
                continue;
            }
            let width = plan.signals[usize::from(signal)].width.max(1);
            let mut emit = |lo, hi| {
                if lo < hi {
                    out.push(Term {
                        signal,
                        edge: None,
                        bits: ((lo, hi) != (0, width)).then_some((lo, hi)),
                    });
                }
            };
            merge(&mut access.reads);
            merge(&mut access.writes);
            let mut writes = access.writes.into_iter().peekable();
            for (mut start, end) in access.reads {
                while let Some(&(lo, hi)) = writes.peek() {
                    if lo >= end {
                        break;
                    }
                    emit(start, lo);
                    start = start.max(hi);
                    if hi >= end {
                        break;
                    }
                    writes.next();
                }
                emit(start, end);
            }
        }
        out
    }
}

fn merge(ranges: &mut Vec<Interval>) {
    ranges.sort_unstable();
    let mut len = 0;
    for i in 0..ranges.len() {
        let (lo, hi) = ranges[i];
        if len > 0 && ranges[len - 1].1 >= lo {
            ranges[len - 1].1 = ranges[len - 1].1.max(hi);
        } else {
            ranges[len] = (lo, hi);
            len += 1;
        }
    }
    ranges.truncate(len);
}

// Signal reads have no common-subexpression elimination across source
// occurrences. Narrow only a read with a single, statically selected use.
// A run-time index reads the entire prefix plus the index itself.
fn projections(function: &CfgFunction) -> HashMap<ValueId, std::ops::Range<i64>> {
    use super::digital::IndexedOrigin;
    let mut selected = HashMap::new();
    let mut converted = Vec::new();
    for node in &function.values {
        let (input, positions) = match node.kind {
            Kind::DigitalPartSelect {
                input,
                msb,
                lsb,
                resize: false,
            } => (input, msb.min(lsb)..msb.max(lsb).saturating_add(1)),
            Kind::DigitalBitSelect {
                input,
                index,
                signed,
                bounds: (msb, lsb),
            } => match packed_index(function, index, signed) {
                Coordinate::Dynamic => continue,
                Coordinate::Invalid => (input, 0..0),
                Coordinate::Known(bit) => {
                    let pos = VectorBounds { msb, lsb }.position_of(bit);
                    (input, pos..pos.saturating_add(1))
                }
            },
            Kind::DigitalIndexedPartSelect {
                input,
                base,
                signed,
                width,
                ascending,
                origin,
                bounds: (msb, lsb),
            } => {
                let bounds = VectorBounds { msb, lsb };
                let span = |low: u32, width: u32| i64::from(low)..i64::from(low) + i64::from(width);
                let positions = match origin {
                    IndexedOrigin::Dynamic(row) | IndexedOrigin::Field { row, .. }
                        if matches!(packed_index(function, row, false), Coordinate::Invalid) =>
                    {
                        0..0
                    }
                    IndexedOrigin::Field {
                        offset,
                        width,
                        stride: 0,
                        ..
                    } => span(offset, width),
                    IndexedOrigin::Dynamic(_) | IndexedOrigin::Field { .. } => continue,
                    IndexedOrigin::Fixed(_) | IndexedOrigin::Whole => {
                        let offset = if let IndexedOrigin::Fixed(offset) = origin {
                            offset
                        } else {
                            0
                        };
                        match packed_index(function, base, signed) {
                            Coordinate::Dynamic if matches!(origin, IndexedOrigin::Whole) => {
                                continue;
                            }
                            Coordinate::Dynamic => span(offset, bounds.width()),
                            Coordinate::Invalid => 0..0,
                            Coordinate::Known(base) => {
                                indexed_slice(bounds, base, width, ascending, offset)
                                    .map_or(0..0, |slice| span(slice.storage, slice.width))
                            }
                        }
                    }
                };
                // A two-state member of a mixed packed record is coerced
                // before selection. The conversion preserves bit positions.
                if matches!(
                    origin,
                    IndexedOrigin::Fixed(_) | IndexedOrigin::Field { .. }
                ) && let Some(Kind::DigitalToTwoState { input: source }) =
                    function.values.get(usize::from(input)).map(|v| &v.kind)
                {
                    selected.insert(*source, positions.clone());
                    converted.push((input, *source));
                }
                (input, positions)
            }
            _ => continue,
        };
        selected.insert(input, positions);
    }
    if !selected.is_empty() {
        let mut seen = BTreeSet::new();
        for node in &function.values {
            for operand in node.kind.operands() {
                if selected.contains_key(&operand) && !seen.insert(operand) {
                    selected.remove(&operand);
                }
            }
        }
        for block in &function.blocks {
            match &block.terminator {
                CfgTerminator::Jump { args, .. } => {
                    for id in args {
                        selected.remove(id);
                    }
                }
                CfgTerminator::Branch {
                    condition,
                    then_args,
                    else_args,
                    ..
                } => {
                    selected.remove(condition);
                    for id in then_args.iter().chain(else_args) {
                        selected.remove(id);
                    }
                }
                CfgTerminator::Wait {
                    wait, resume_args, ..
                } => {
                    for id in wait.operands().iter().chain(resume_args) {
                        selected.remove(id);
                    }
                }
                _ => {}
            }
        }
    }
    // Both the read and the conversion must have a single selected use.
    for (conversion, source) in converted {
        if !selected.contains_key(&conversion) {
            selected.remove(&source);
        }
    }
    selected
}
