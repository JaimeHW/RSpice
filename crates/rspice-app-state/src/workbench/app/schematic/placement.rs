//! Arm the schematic's placement cursor from a catalog placement payload: a
//! frozen cell binding, or either shape a library part places as. Each is an
//! operation on the model alone, so every feature that places a part arms it
//! the same way.

use rspice_schematic_editor::session::placement::{PendingLibraryCellPlacement, PendingPartModel};

use super::edit_authority::schematic_editor_request_source;
use crate::state::part_placement::PartPlacement;
use crate::state::{CellViewRef, ComponentType, LibraryCellInstance, Tool, ViewType};
use crate::workbench::app_state::model::Model;

/// The schematic a part placed from another page goes on: the one in front,
/// else the one last in front while a symbol or a source is, else the
/// project's top schematic. None when the project has none of them.
pub fn schematic_to_place_on(model: &Model) -> Option<CellViewRef> {
    let content = &model.workspace.content;
    [
        Some(content.active_view.clone()),
        model.workspace.last_schematic().cloned(),
        Some(content.project.top_reference()),
    ]
    .into_iter()
    .flatten()
    .find(|reference| {
        matches!(
            model.cell_view_type(reference),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
    })
}

/// Arm a frozen cell binding on the model's schematic.
pub fn arm_cell_instance(model: &mut Model, binding: LibraryCellInstance) -> String {
    let label = format!("{}/{}", binding.library, binding.cell);
    model.schematic.session.editor.pending_library_cell = Some(PendingLibraryCellPlacement::new(
        binding,
        schematic_editor_request_source(model),
    ));
    model
        .schematic
        .arm_tool(Tool::Place(ComponentType::CellInstance));
    label
}

/// Arm either shape a library part places as: a cell instance over a
/// subcircuit's ports, or a native device carrying its card.
pub fn arm_part_placement(model: &mut Model, placement: PartPlacement) -> String {
    let label = placement.armed_label();
    match placement {
        PartPlacement::CellInstance(binding) => {
            arm_cell_instance(model, *binding);
        }
        PartPlacement::NativeDevice {
            component_type,
            variant,
            model: part_model,
            library,
        } => {
            model.schematic.session.editor.pending_library_cell = None;
            model.schematic.arm_tool(Tool::Place(component_type));
            model.schematic.session.editor.pending_part_model = Some(PendingPartModel {
                tool: Tool::Place(component_type),
                model: part_model,
                variant,
                library,
            });
        }
    }
    label
}
