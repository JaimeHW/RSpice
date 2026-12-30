//! Leaving parts out of simulation, from the canvas menu and the inspector.
//!
//! The flag is the part's own, as QSPICE's Do Not Stuff and KiCad's Exclude
//! from simulation are: the part stays on the sheet, drawn dimmed, and no run
//! or netlist states it. Turning it on or off is one step of the history.

use std::collections::HashSet;

use rspice_ui_kit::widgets::CheckState;

use crate::state::SchematicState;

/// The words of the canvas menu's row and the inspector's switch.
pub(crate) const EXCLUDE_FROM_SIMULATION: &str = "Exclude from simulation";

/// How many of the parts `ids` names are left out of simulation: all of
/// them, some, or none. Ids that name no part are not counted.
pub(crate) fn exclusion_state(schematic: &SchematicState, ids: &[u64]) -> CheckState {
    let ids = ids.iter().collect::<HashSet<_>>();
    let (excluded, parts) = schematic
        .document()
        .components
        .iter()
        .filter(|component| ids.contains(&component.id))
        .fold((0, 0), |(excluded, parts), component| {
            (
                excluded + usize::from(component.is_excluded_from_simulation()),
                parts + 1,
            )
        });
    if parts == 0 {
        return CheckState::Off;
    }
    CheckState::of(excluded, parts)
}

/// Leave the parts `ids` names out of simulation, or put them back, as one
/// step of the history, and say what changed. `None` when nothing did.
pub(crate) fn set_excluded_from_simulation(
    schematic: &mut SchematicState,
    ids: &[u64],
    excluded: bool,
) -> Option<String> {
    let wanted = ids.iter().collect::<HashSet<_>>();
    let named = schematic
        .document()
        .components
        .iter()
        .filter(|component| {
            wanted.contains(&component.id) && component.is_excluded_from_simulation() != excluded
        })
        .map(|component| {
            if component.name.trim().is_empty() {
                component.kind_name().into_owned()
            } else {
                component.name.clone()
            }
        })
        .collect::<Vec<_>>();
    let changed = schematic.set_excluded_from_simulation(ids, excluded);
    if changed == 0 {
        return None;
    }
    let state = if excluded {
        "excluded from"
    } else {
        "included in"
    };
    Some(match named.as_slice() {
        [part] if changed == 1 => format!("{part} is {state} simulation."),
        _ => format!("{changed} parts are {state} simulation."),
    })
}
