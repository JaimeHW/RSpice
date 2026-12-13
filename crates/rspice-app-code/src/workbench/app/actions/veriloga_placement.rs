//! Place in <schematic>: a Verilog-A device put on a schematic from its own
//! view.
//!
//! The device in front is offered to one schematic: the one New Verilog-A
//! device… was opened from while that tab is open, else the schematic tab in
//! front most recently, else the design's top schematic, and never one of
//! the device's own cell. Every other open schematic tab is offered beside
//! it. Placing switches to the schematic and arms the device there, as the
//! shelf arms a cell, as often as the reader likes.

use crate::state::{
    CellViewRef, LibraryCellInstance, VerilogAPlacementHandoff, ViewType,
    library_cell_placement_candidate,
};
use crate::workbench::app_state::Model;
use crate::workbench::documents::source_editing::{
    VerilogAModuleStanding, VerilogAWorkbenchState, selected_veriloga_source_in, veriloga_standing,
};
use rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW;

/// Why the device in front cannot be placed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerilogAPlaceRefusal {
    /// Its view is no longer a cell view a placement can bind.
    NotACellView,
    /// Its module has never been compiled.
    NotCompiled,
    /// Its module, as it stands, did not compile.
    CompileFailed,
    /// Its module declares no port, so an instance has nothing to wire.
    NoPorts,
    /// Its cell has no symbol to draw an instance with.
    NoSymbol,
    /// The shelf's reason it cannot be placed.
    Unplaceable(String),
    /// The design has no schematic to place it in.
    NoSchematic,
}

impl VerilogAPlaceRefusal {
    /// The sentence a greyed Place in <schematic> says for the device at
    /// `view`.
    #[must_use]
    pub fn sentence(&self, view: &CellViewRef) -> String {
        let cell = &view.cell;
        match self {
            Self::NotACellView => format!("{} is no longer a cell view.", view.display_path()),
            Self::NotCompiled => format!("{cell} cannot be placed until its module is compiled."),
            Self::CompileFailed => {
                format!("{cell} cannot be placed until its module compiles without errors.")
            }
            Self::NoPorts => {
                format!("{cell} cannot be placed until its module declares a port and compiles.")
            }
            Self::NoSymbol => {
                format!("{cell} has no symbol to place; compile its module to draw one.")
            }
            Self::Unplaceable(reason) => format!("{cell} cannot be placed yet: {reason}."),
            Self::NoSchematic => format!("There is no schematic to place {cell} in."),
        }
    }
}

/// The Verilog-A device whose view is in front, with the schematic it is
/// offered to first; `None` when no Verilog-A view is.
pub fn front_veriloga_device(
    model: &Model,
    state: &VerilogAWorkbenchState,
) -> Option<VerilogAPlacementHandoff> {
    let content = &model.workspace.content;
    if !content.active_view_is_hdl_source() {
        return None;
    }
    let view = &content.active_view;
    Some(
        state
            .placement_handoffs
            .iter()
            .find(|handoff| &handoff.view == view)
            .cloned()
            .unwrap_or_else(|| VerilogAPlacementHandoff {
                view: view.clone(),
                schematic: None,
            }),
    )
}

/// Where `handoff`'s device is placed: the schematic it remembers while its
/// tab is open, else the schematic tab in front most recently, else the
/// design's top schematic. Never a schematic of the device's own cell, and
/// `None` when the design has no schematic to offer.
pub fn veriloga_placement_target(
    model: &Model,
    handoff: &VerilogAPlacementHandoff,
) -> Option<CellViewRef> {
    handoff
        .schematic
        .iter()
        .chain(model.workspace.recent_schematics())
        .find(|reference| tab_open(model, reference) && places(model, handoff, reference))
        .cloned()
        .or_else(|| {
            let top = model.workspace.content.project.top_reference();
            places(model, handoff, &top).then_some(top)
        })
}

/// The other open schematic tabs `handoff`'s device can be placed in, in
/// tab order: every one but `target` and those of the device's own cell.
pub fn other_placement_targets(
    model: &Model,
    handoff: &VerilogAPlacementHandoff,
    target: Option<&CellViewRef>,
) -> Vec<CellViewRef> {
    model
        .workspace
        .content
        .open_views
        .iter()
        .map(|open| &open.reference)
        .filter(|reference| Some(*reference) != target && places(model, handoff, reference))
        .cloned()
        .collect()
}

/// Why `handoff`'s device cannot be placed now, as Place in <schematic>
/// says it, greyed; `None` when it can.
#[must_use]
pub fn veriloga_placement_refusal(
    model: &Model,
    state: &VerilogAWorkbenchState,
    handoff: &VerilogAPlacementHandoff,
) -> Option<VerilogAPlaceRefusal> {
    match veriloga_placement_binding(model, state, handoff) {
        Err(refusal) => Some(refusal),
        Ok(_) => veriloga_placement_target(model, handoff)
            .is_none()
            .then_some(VerilogAPlaceRefusal::NoSchematic),
    }
}

/// What placing `handoff`'s device binds, when there is something to place:
/// its module compiled, with a port, and its cell has a symbol.
pub fn veriloga_placement_binding(
    model: &Model,
    state: &VerilogAWorkbenchState,
    handoff: &VerilogAPlacementHandoff,
) -> Result<LibraryCellInstance, VerilogAPlaceRefusal> {
    let candidate =
        library_cell_placement_candidate(&model.library_manager, &model.workspace, &handoff.view)
            .ok_or(VerilogAPlaceRefusal::NotACellView)?;
    if let Ok(selected) = selected_veriloga_source_in(model)
        && selected.view() == &handoff.view
    {
        match veriloga_standing(state, &selected) {
            VerilogAModuleStanding::NotCompiled => return Err(VerilogAPlaceRefusal::NotCompiled),
            VerilogAModuleStanding::Failed { .. } => {
                return Err(VerilogAPlaceRefusal::CompileFailed);
            }
            VerilogAModuleStanding::Compiling(_)
            | VerilogAModuleStanding::Waiting
            | VerilogAModuleStanding::Compiled { .. }
            | VerilogAModuleStanding::Edited => {}
        }
    }
    if !candidate.ready {
        // The shelf's own test: a source that binds, and no port to wire.
        return Err(
            if candidate.binding.source_path.is_some()
                && candidate.binding.terminal_order.is_empty()
            {
                VerilogAPlaceRefusal::NoPorts
            } else {
                VerilogAPlaceRefusal::Unplaceable(candidate.unavailable_reason)
            },
        );
    }
    let symbol = model
        .library_manager
        .get_library(&handoff.view.library)
        .and_then(|library| library.get_cell(&handoff.view.cell))
        .and_then(|cell| cell.get_view(GENERATED_SYMBOL_VIEW));
    if symbol.is_none() {
        return Err(VerilogAPlaceRefusal::NoSymbol);
    }
    Ok(candidate.binding)
}

/// Whether `reference` is open as a tab.
fn tab_open(model: &Model, reference: &CellViewRef) -> bool {
    model
        .workspace
        .content
        .open_views
        .iter()
        .any(|open| &open.reference == reference)
}

/// Whether `handoff`'s device can be placed in `reference`: a schematic or a
/// testbench of a cell other than the device's own.
fn places(model: &Model, handoff: &VerilogAPlacementHandoff, reference: &CellViewRef) -> bool {
    let own = &handoff.view;
    !(reference.library == own.library && reference.cell == own.cell)
        && model
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .is_some_and(|view| matches!(view.view_type, ViewType::Schematic | ViewType::Testbench))
}
