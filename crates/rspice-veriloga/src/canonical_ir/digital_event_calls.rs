//! Evaluate functions in analog event controls without entering the signal
//! store as a writer. The observer runs while the host is publishing a write.
//! Ordinary digital callers retain the function's original storage.
use std::collections::{BTreeSet, HashMap, HashSet};

use super::digital::{
    AnalogEventExpression, DigitalRoutine, DigitalRoutineId, DigitalRoutineKind,
    DigitalRoutineStorage, DigitalWriteSelect,
};
use super::ids::{DigitalSignalId, ValueId};
use super::{CfgFunction, CfgTerminator, CfgValueKind as Kind, digital_validate};

fn calls(function: &CfgFunction) -> impl Iterator<Item = DigitalRoutineId> + '_ {
    function.values.iter().filter_map(|value| match value.kind {
        Kind::DigitalCall { routine, .. } => Some(routine),
        _ => None,
    })
}

/// Iterative postorder. A shared subroutine is handled once even when the
/// source has many paths to it. A call to an unfinished ancestor is a cycle.
fn callees(
    function: &CfgFunction,
    routines: &[DigitalRoutine],
) -> Result<Vec<DigitalRoutineId>, String> {
    let mut pending: Vec<_> = calls(function).map(|id| (id, false)).collect();
    let mut visited = HashMap::new();
    let mut ordered = Vec::new();
    while let Some((id, leaving)) = pending.pop() {
        if leaving {
            visited.insert(id, true);
            ordered.push(id);
            continue;
        }
        let routine = routines
            .get(id.index())
            .ok_or("event call names an absent routine")?;
        match visited.get(&id) {
            Some(true) => continue,
            Some(false) => {
                return Err(format!(
                    "analog event function `{}` is recursive",
                    routine.name
                ));
            }
            None => {}
        }
        visited.insert(id, false);
        pending.push((id, true));
        pending.extend(calls(&routine.function).map(|id| (id, false)));
    }
    Ok(ordered)
}

fn remap(function: &mut CfgFunction, private: &HashMap<DigitalRoutineId, DigitalRoutineId>) {
    for value in &mut function.values {
        if let Kind::DigitalCall { routine, .. } = &mut value.kind
            && let Some(id) = private.get(routine)
        {
            *routine = *id;
        }
    }
}

/// Materialize an observation-only activation for each static function
/// and for any automatic caller needing a redirected call. Never alter the
/// routine a process, continuous assignment or other host entry point calls.
pub(super) fn bind(
    event: &mut AnalogEventExpression,
    routines: &mut Vec<DigitalRoutine>,
    shared: &HashSet<DigitalRoutineId>,
    private: &mut HashMap<DigitalRoutineId, DigitalRoutineId>,
) -> Result<(), String> {
    let function = &mut event.value.evaluator.function;
    for id in callees(function, routines)? {
        let source = &routines[id.index()];
        if private.contains_key(&id)
            || (source.automatic
                && !calls(&source.function).any(|child| private.contains_key(&child)))
        {
            continue;
        }
        let mut copy = source.clone();
        if !copy.automatic {
            if shared.contains(&id) {
                return Err(static_state(source));
            }
            isolate(&mut copy)?;
        }
        remap(&mut copy.function, private);
        copy.id = DigitalRoutineId(
            u32::try_from(routines.len()).map_err(|_| "too many analog event functions")?,
        );
        private.insert(id, copy.id);
        routines.push(copy);
    }
    remap(function, private);
    event.value.dependencies = dependencies(function, event.value.result, routines)?;
    Ok(())
}

fn static_state(routine: &DigitalRoutine) -> String {
    format!(
        "analog event function `{}` may observe static state. Declare an automatic function and assign the result on every path",
        routine.name
    )
}

fn isolate(routine: &mut DigitalRoutine) -> Result<(), String> {
    use DigitalRoutineStorage::{Signal, Slot};
    let Some(Signal(result)) = routine.result.as_ref().map(|r| r.storage) else {
        return Err(static_state(routine));
    };
    let mut slots = HashMap::new();
    for param in routine.params.iter_mut().chain(&mut routine.result) {
        let Signal(signal) = param.storage else {
            return Err("static event function has inconsistent storage".into());
        };
        let slot = routine.frame_slots.len() as u32;
        routine.frame_slots.push(param.value_type);
        param.storage = Slot(slot);
        slots.insert(signal, slot);
    }
    for value in &mut routine.function.values {
        match &value.kind {
            Kind::DigitalSignalRead { signal } | Kind::DigitalRealSignalRead { signal } => {
                if let Some(&slot) = slots.get(signal) {
                    value.kind = Kind::FrameSlotRead { slot, index: None };
                }
            }
            Kind::DigitalBlockingWrite { target, value: rhs }
                if target.signal == result && target.select == DigitalWriteSelect::Whole =>
            {
                value.kind = Kind::FrameSlotWrite {
                    index: None,
                    slot: slots[&result],
                    value: *rhs,
                };
            }
            _ => {}
        }
    }
    // The previous result is a static function's only remaining potential
    // input. A read or return before a complete assignment would retain it.
    let function = &routine.function;
    let output = slots[&result];
    let mut pending = vec![function.entry];
    let mut seen = HashSet::new();
    'path: while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let block = function.block(id);
        for instruction in &block.instructions {
            match function.value(instruction.result).kind {
                Kind::FrameSlotWrite { slot, .. } if slot == output => continue 'path,
                Kind::FrameSlotRead { slot, .. } if slot == output => {
                    return Err(static_state(routine));
                }
                _ => {}
            }
        }
        if matches!(block.terminator, CfgTerminator::Return) {
            return Err(static_state(routine));
        }
        pending.extend(block.successors());
    }
    routine.automatic = true;
    Ok(())
}

/// No subscription can wake this observer just because the wall clock,
/// driver query or task activation changed.
fn requires_host(function: &CfgFunction) -> bool {
    function.values.iter().any(|value| {
        matches!(
            value.kind,
            Kind::DigitalTime { .. }
                | Kind::DigitalDriverQuery { .. }
                | Kind::DigitalResolverDriverCount
                | Kind::DigitalResolverDriver { .. }
                | Kind::DigitalRoutineOutput { .. }
                | Kind::DigitalRoutineCompleted
                | Kind::DigitalUnwinding { .. }
                | Kind::DigitalOverride { .. }
        )
    })
}

/// Recompute from the executable graph on load and again after linking.
/// In particular, a call with only constant arguments can read module nets.
pub(super) fn dependencies(
    function: &CfgFunction,
    result: ValueId,
    routines: &[DigitalRoutine],
) -> Result<Vec<DigitalSignalId>, String> {
    if function.values.iter().any(|value| {
        matches!(
            value.kind,
            Kind::FrameSlotRead { .. } | Kind::FrameSlotWrite { .. } | Kind::DigitalOverride { .. }
        )
    }) {
        return Err("analog event expression cannot capture process state".into());
    }
    if requires_host(function) {
        return Err("analog event expressions must be pure and independent of host state. Subscribe to a signal change or use @(timer(...)) for scheduled sampling".into());
    }
    let direct = digital_validate::expression_dependencies(function, result)?;
    let order = callees(function, routines)?;
    if order.is_empty() {
        return Ok(direct);
    }
    let mut inputs = BTreeSet::from_iter(direct);
    for id in order {
        let routine = &routines[id.index()];
        if !routine.automatic
            || routine.kind != DigitalRoutineKind::Function
            || routine.params.iter().any(|param| param.is_output())
        {
            return Err(format!(
                "analog event call `{}` requires an automatic function with only input arguments",
                routine.name
            ));
        }
        let body = &routine.function;
        if requires_host(body) {
            return Err(format!(
                "analog event function `{}` must be pure and independent of host state. Subscribe to a signal change or use @(timer(...)) for scheduled sampling",
                routine.name
            ));
        }
        body.validate().map_err(|error| error.to_string())?;
        digital_validate::event_flow(body, None)?;
        digital_validate::pure_reads(body, true, &mut inputs)
            .map_err(|detail| format!("analog event function `{}`: {detail}", routine.name))?;
    }
    Ok(inputs.into_iter().collect())
}
